use std::collections::HashSet;
use std::path::PathBuf;

use vexel_protocol::{Appearance, Theme};
use vexel_ui::{
    draw_confirm_modal, draw_spinner, Canvas, Color, ModalFocus, ScrollbarHit, ScrollbarMetrics,
    TextAlign, TextEngine, TextInput, TextInputDrawResult, TextStyle, UiRect,
};

use crate::fs_ops::{format_size, EntryKind, FileEntry, PlaceKind, SidebarPlace, SortColumn};
use crate::network::{NetworkBookmark, NetworkMount, NetworkProtocol};
use crate::sidebar;
use crate::thumbs::{can_thumbnail, ThumbBitmap, ThumbKey, ThumbnailCache};

/// Index of the sidebar in [`FilesRenderer::scrollbars`], after the two panes.
pub const SIDEBAR_SCROLLBAR: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    List,
    Icons,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        let x = px.round() as i32;
        let y = py.round() as i32;
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    Open,
    ContentSearch,
    OpenLocation,
    RemoveRecent,
    ClearRecent,
    OpenWith,
    OpenInNewTab,
    OpenInEditor,
    Copy,
    Cut,
    Paste,
    Duplicate,
    Rename,
    CopyPath,
    ExtractArchive,
    ExtractRecursive,
    CompressTarGz,
    RecursiveSearch,
    Trash,
    PermanentDelete,
    Restore,
    /// Copy entries of a snapshot back to their live places.
    SnapshotRestore,
    PreviousVersions,
    EmptyTrash,
    AddBookmark,
    RemoveBookmark,
    Properties,
    RenameBookmark,
    NewFolder,
    NewFile,
    OpenTerminal,
    ToggleViewMode,
    ToggleThumbnails,
    OpenNetworkDialog,
    ToggleHidden,
    Refresh,
}

#[derive(Debug, Clone)]
pub enum ContextMenuEntry {
    Item {
        action: ContextAction,
        label: String,
        shortcut: &'static str,
        enabled: bool,
        danger: bool,
    },
    Separator,
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub anchor_x: f64,
    pub anchor_y: f64,
    pub entries: Vec<ContextMenuEntry>,
    pub selected: Option<usize>,
}

impl ContextMenuState {
    pub fn move_selection(&mut self, delta: isize) {
        let selectable: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                ContextMenuEntry::Item { enabled: true, .. } => Some(i),
                _ => None,
            })
            .collect();
        if selectable.is_empty() {
            self.selected = None;
            return;
        }
        let next = match self
            .selected
            .and_then(|s| selectable.iter().position(|&i| i == s))
        {
            Some(pos) => {
                let len = selectable.len() as isize;
                let idx = (pos as isize + delta).rem_euclid(len) as usize;
                selectable[idx]
            }
            None => {
                if delta >= 0 {
                    selectable[0]
                } else {
                    *selectable.last().unwrap()
                }
            }
        };
        self.selected = Some(next);
    }

    pub fn selected_action(&self) -> Option<ContextAction> {
        let idx = self.selected?;
        match self.entries.get(idx)? {
            ContextMenuEntry::Item {
                action,
                enabled: true,
                ..
            } => Some(*action),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetField {
    Host,
    Share,
    Username,
    Password,
}

impl NetField {
    pub fn next(self, proto: NetworkProtocol) -> Self {
        match proto {
            NetworkProtocol::Smb => match self {
                NetField::Host => NetField::Share,
                NetField::Share => NetField::Username,
                NetField::Username => NetField::Password,
                NetField::Password => NetField::Host,
            },
            NetworkProtocol::Nfs => match self {
                NetField::Host => NetField::Share,
                NetField::Share | NetField::Username | NetField::Password => NetField::Host,
            },
        }
    }

    pub fn prev(self, proto: NetworkProtocol) -> Self {
        match proto {
            NetworkProtocol::Smb => match self {
                NetField::Host => NetField::Password,
                NetField::Share => NetField::Host,
                NetField::Username => NetField::Share,
                NetField::Password => NetField::Username,
            },
            NetworkProtocol::Nfs => match self {
                NetField::Host => NetField::Share,
                NetField::Share | NetField::Username | NetField::Password => NetField::Host,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetworkDialogState {
    pub protocol: NetworkProtocol,
    pub host: String,
    pub share: String,
    pub subpath: String,
    pub username: String,
    pub domain: String,
    pub password: String,
    pub save_bookmark: bool,
    pub active_field: NetField,
    pub discovered_shares: Vec<String>,
    pub busy_msg: Option<String>,
    pub error_msg: Option<String>,
}

impl NetworkDialogState {
    pub fn new(proto: NetworkProtocol) -> Self {
        Self {
            protocol: proto,
            host: String::new(),
            share: String::new(),
            subpath: String::new(),
            username: String::new(),
            domain: String::new(),
            password: String::new(),
            save_bookmark: true,
            active_field: NetField::Host,
            discovered_shares: Vec::new(),
            busy_msg: None,
            error_msg: None,
        }
    }

    pub fn active_buf_mut(&mut self) -> &mut String {
        match self.active_field {
            NetField::Host => &mut self.host,
            NetField::Share => &mut self.share,
            NetField::Username => &mut self.username,
            NetField::Password => &mut self.password,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiHit {
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
    Back,
    Forward,
    Up,
    SetViewMode(ViewMode),
    ToggleHidden,
    ToggleDualPane,
    NewFolder,
    OpenTerminal,
    FocusPathEdit,
    Breadcrumb(PathBuf),
    Sidebar(PathBuf),
    UnmountNetwork(usize),
    ConnectBookmark(usize),
    RemoveBookmark(usize),
    OpenNetworkDialog,
    SortBy(usize, SortColumn), // (pane_idx, col)
    PaneRow(usize, usize),     // (pane_idx, entry_idx)
    PaneArea(usize),
    ContextItem(ContextAction),
    NetDialogProto(NetworkProtocol),
    NetDialogField(NetField),
    NetDialogProbe,
    NetDialogPickShare(String),
    NetDialogToggleSave,
    NetDialogSubmit,
    NetDialogCancel,
    CancelJobs,
    TogglePreview,
    ChooserAccept,
    ChooserCancel,
    ChooserFilter,
    ChooserChoice(usize),
    ChooserName,
    MountDrive(usize),
    EjectDrive(usize),
    /// Button of a pane banner: `(pane, button id)`.
    Banner(usize, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    None,
    PathEdit,
    Filter,
    RecursiveSearch,
    NewFolder,
    NewFile,
    Rename,
}

impl InputMode {
    /// The field takes a new file name (not a path or a search).
    pub fn takes_name(self) -> bool {
        matches!(self, Self::Rename | Self::NewFolder | Self::NewFile)
    }
}

#[derive(Debug, Clone)]
pub struct PaneView<'a> {
    pub dir: &'a PathBuf,
    pub entries: &'a [FileEntry],
    pub selected: usize,
    pub selected_set: &'a HashSet<usize>,
    /// First visible row index (1 item per row in List mode; `grid_cols` items per row in Icons mode).
    pub scroll: usize,
    pub sort_col: SortColumn,
    pub sort_asc: bool,
    pub filter: &'a str,
    pub error: Option<&'a str>,
    pub view_mode: ViewMode,
    pub network_proto: Option<NetworkProtocol>,
    pub banner: Option<&'a PaneBanner>,
    pub git: Option<&'a crate::git::GitView>,
}

/// Strip above a pane's list for special folders (trash, search results, ...).
#[derive(Debug, Clone)]
pub struct PaneBanner {
    pub text: String,
    /// `(id, label, danger)`
    pub buttons: Vec<(u32, String, bool)>,
}

#[derive(Debug, Clone, Copy)]
pub struct DragVisual<'a> {
    pub label: &'a str,
    pub count: usize,
    pub x: f64,
    pub y: f64,
    pub is_copy: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ConfirmModalView<'a> {
    pub title: &'a str,
    pub message: &'a str,
    pub confirm_label: &'a str,
    pub cancel_label: &'a str,
    pub focus: ModalFocus,
}

/// The bottom bar while vexel-files runs as a file picker (`--choose`).
pub struct ChooserView<'a> {
    /// Save mode: the file name field.
    pub name: Option<&'a mut TextInput>,
    pub name_focused: bool,
    /// Open mode: what Accept would pick.
    pub summary: String,
    pub filter_label: Option<String>,
    pub choices: Vec<String>,
    pub accept_label: String,
    pub accept_enabled: bool,
}

/// What the preview panel (F9) shows for the selected entry.
#[derive(Clone)]
pub struct PreviewPanelData {
    pub preview: Option<crate::preview::Preview>,
    pub name: String,
    pub badge: String,
    pub is_dir: bool,
    /// `(label, value)` rows under the name.
    pub fields: Vec<(String, String)>,
}

pub struct FilesRenderer {
    /// Recursive search looks into contents (changes the input prompt).
    pub search_content: bool,
    /// Set by the app before `render` when the preview panel is on.
    pub preview_panel: Option<PreviewPanelData>,
    pub hit_zones: Vec<(Rect, UiHit)>,
    pub ctx_hit_zones: Vec<(Rect, UiHit)>,
    pub ctx_rect: Option<Rect>,
    pub modal_hit_zones: Vec<(Rect, UiHit)>,
    pub modal_rect: Option<Rect>,
    pub hovered: Option<UiHit>,
    pub hovered_scrollbar: Option<usize>,
    pub hovered_confirm: Option<bool>,
    pub render_scale: f32,
    pub pane_rects: [Option<Rect>; 2],
    /// Of the two panes and the sidebar ([`SIDEBAR_SCROLLBAR`]).
    pub scrollbars: [Option<ScrollbarMetrics>; 3],
    pub sidebar_rect: Option<Rect>,
    /// Topmost sidebar row in view; kept in range by `render`.
    pub sidebar_scroll: usize,
    pub sidebar_max_scroll: usize,
    /// Height of a sidebar entry in buffer pixels.
    pub sidebar_row_px: f32,
    pub visible_rows_per_pane: [usize; 2],
    pub grid_cols_per_pane: [usize; 2],
    /// Height of one row (of a list or of icons) in buffer pixels.
    pub row_px_per_pane: [f32; 2],
    pub inline_input_draw: Option<TextInputDrawResult>,
    pub confirm_rects: Option<(UiRect, UiRect)>,
    /// Thumbnails needed for the currently visible viewport (+ 1 prefetch row).
    pub visible_thumb_requests: Vec<(ThumbKey, bool)>,
}

impl FilesRenderer {
    pub fn new() -> Self {
        Self {
            search_content: false,
            preview_panel: None,
            hit_zones: Vec::new(),
            ctx_hit_zones: Vec::new(),
            ctx_rect: None,
            modal_hit_zones: Vec::new(),
            modal_rect: None,
            hovered: None,
            hovered_scrollbar: None,
            hovered_confirm: None,
            render_scale: 2.0,
            pane_rects: [None, None],
            scrollbars: [None; 3],
            sidebar_rect: None,
            sidebar_scroll: 0,
            sidebar_max_scroll: 0,
            sidebar_row_px: 56.0,
            visible_rows_per_pane: [18, 18],
            grid_cols_per_pane: [1, 1],
            row_px_per_pane: [60.0, 60.0],
            inline_input_draw: None,
            confirm_rects: None,
            visible_thumb_requests: Vec::new(),
        }
    }

    pub fn clear_context_menu(&mut self) {
        self.ctx_hit_zones.clear();
        self.ctx_rect = None;
        if matches!(self.hovered, Some(UiHit::ContextItem(_))) {
            self.hovered = None;
        }
    }

    pub fn clear_modal(&mut self) {
        self.modal_hit_zones.clear();
        self.modal_rect = None;
    }

    pub fn is_inside_context_menu(&self, logical_x: f64, logical_y: f64) -> bool {
        let Some(r) = self.ctx_rect else {
            return false;
        };
        let s = self.render_scale as f64;
        r.contains(logical_x * s, logical_y * s)
    }

    pub fn is_inside_modal(&self, logical_x: f64, logical_y: f64) -> bool {
        let Some(r) = self.modal_rect else {
            return false;
        };
        let s = self.render_scale as f64;
        r.contains(logical_x * s, logical_y * s)
    }

    pub fn hit_test(&self, logical_x: f64, logical_y: f64) -> Option<UiHit> {
        let s = self.render_scale as f64;
        let px = logical_x * s;
        let py = logical_y * s;

        if self.modal_rect.is_some() {
            for (rect, hit) in &self.modal_hit_zones {
                if rect.contains(px, py) {
                    return Some(hit.clone());
                }
            }
            return None;
        }

        if let Some(menu_r) = self.ctx_rect {
            if menu_r.contains(px, py) {
                for (rect, hit) in &self.ctx_hit_zones {
                    if rect.contains(px, py) {
                        return Some(hit.clone());
                    }
                }
                return None;
            }
        }
        for (rect, hit) in &self.hit_zones {
            if rect.contains(px, py) {
                return Some(hit.clone());
            }
        }
        None
    }

    pub fn pane_under(&self, logical_x: f64, logical_y: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (idx, rect) in self.pane_rects.iter().enumerate() {
            if let Some(r) = rect {
                if r.contains(logical_x * s, logical_y * s) {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// Whether the pointer is over the sidebar and the sidebar has more than fits.
    pub fn over_scrolling_sidebar(&self, logical_x: f64, logical_y: f64) -> bool {
        let s = self.render_scale as f64;
        self.sidebar_max_scroll > 0
            && self
                .sidebar_rect
                .is_some_and(|r| r.contains(logical_x * s, logical_y * s))
    }

    /// False if the sidebar already is at its end.
    pub fn scroll_sidebar(&mut self, rows: i32) -> bool {
        let next = self
            .sidebar_scroll
            .saturating_add_signed(rows as isize)
            .min(self.sidebar_max_scroll);
        let moved = next != self.sidebar_scroll;
        self.sidebar_scroll = next;
        moved
    }

    pub fn hit_test_scrollbar(
        &self,
        logical_x: f64,
        logical_y: f64,
    ) -> Option<(usize, ScrollbarMetrics, ScrollbarHit)> {
        let px = (logical_x * self.render_scale as f64) as f32;
        let py = (logical_y * self.render_scale as f64) as f32;
        let slop = 4.0 * self.render_scale;
        for (idx, sb_opt) in self.scrollbars.iter().enumerate() {
            if let Some(sb) = sb_opt {
                let hit = sb.hit_test(px, py, slop);
                if hit != ScrollbarHit::None {
                    return Some((idx, *sb, hit));
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        tab_titles: &[String],
        active_tab: usize,
        places: &[SidebarPlace],
        net_mounts: &[NetworkMount],
        net_bookmarks: &[NetworkBookmark],
        panes: &[PaneView<'_>],
        active_pane: usize,
        dual_pane: bool,
        show_hidden: bool,
        thumbnails_enabled: bool,
        icon_scale: f32,
        thumbs: &ThumbnailCache,
        can_back: bool,
        can_forward: bool,
        input_mode: InputMode,
        input: &mut TextInput,
        status_msg: &str,
        free_space_str: &str,
        clipboard_desc: Option<&str>,
        context_menu: Option<&ContextMenuState>,
        net_dialog: Option<&NetworkDialogState>,
        drag_visual: Option<DragVisual<'_>>,
        confirm_modal: Option<ConfirmModalView<'_>>,
        dragging_scrollbar: Option<usize>,
        busy_elapsed_secs: Option<f32>,
        job_status: Option<(&str, f32)>,
        buf_scale: f32,
        chooser: Option<ChooserView<'_>>,
    ) {
        self.hit_zones.clear();
        self.ctx_hit_zones.clear();
        self.ctx_rect = None;
        self.modal_hit_zones.clear();
        self.modal_rect = None;
        self.pane_rects = [None, None];
        self.scrollbars = [None; 3];
        self.sidebar_rect = None;
        self.inline_input_draw = None;
        self.confirm_rects = None;
        self.visible_thumb_requests.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let bar_bg = Color::from_hex_or(&theme.colors.taskbar, Color::rgba(17, 19, 25, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let warn_col = Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255));
        let folder_col = Color::from_hex_or(theme.colors.folder_color(), warn_col);
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let info_col = Color::from_hex_or(&theme.colors.info, Color::rgba(92, 168, 246, 255));

        let is_light = theme.meta.appearance == Appearance::Light;
        let hover_bg = if is_light {
            Color::rgba(15, 23, 42, 15)
        } else {
            Color::rgba(255, 255, 255, 16)
        };
        let sel_bg = accent.with_alpha(if is_light { 42 } else { 52 });
        let row_alt = if is_light {
            Color::rgba(15, 23, 42, 6)
        } else {
            Color::rgba(255, 255, 255, 5)
        };

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let ui_sz = (theme.typography.base_size * s * 0.94).clamp(11.0, 38.0);
        let small_sz = (theme.typography.base_size * s * 0.80).clamp(10.0, 32.0);
        let mono_sz = (theme.typography.mono_size * s * 0.84).clamp(10.0, 32.0);
        let r_sm = (4.0 * s).clamp(3.0, 8.0);
        let line_t = (1.0 * s).round().max(1.0) as i32;

        canvas.clear(bg);

        // =====================================================================
        // 1. TAB BAR
        // =====================================================================
        let tab_h = (30.0 * s).round() as i32;
        canvas.fill_rect_fast(0, 0, w, tab_h, bar_bg);
        canvas.fill_rect_fast(0, tab_h - line_t, w, line_t, border);

        let mut tx = (6.0 * s).round() as i32;
        let ty = (3.0 * s).round() as i32;
        let th = (tab_h - (6.0 * s).round() as i32).max(16);
        let tgap = (4.0 * s).round() as i32;
        let plus_w = (26.0 * s).round() as i32;
        let max_tabs_r = w - plus_w - (14.0 * s).round() as i32;
        let tab_w = ((max_tabs_r - tx - tgap * (tab_titles.len().saturating_sub(1) as i32))
            / tab_titles.len().max(1) as i32)
            .clamp((100.0 * s).round() as i32, (200.0 * s).round() as i32);

        for (idx, title) in tab_titles.iter().enumerate() {
            if tx + (70.0 * s) as i32 > max_tabs_r {
                break;
            }
            let rect = Rect {
                x: tx,
                y: ty,
                w: tab_w.min(max_tabs_r - tx),
                h: th,
            };
            let active = idx == active_tab;
            if active {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    r_sm,
                    surface,
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    r_sm,
                    line_t as f32,
                    border,
                );
                let bh = (2.0 * s).round().max(2.0);
                canvas.fill_rounded_rect(
                    rect.x as f32 + 8.0 * s,
                    (rect.y + rect.h) as f32 - bh,
                    (rect.w as f32 - 16.0 * s).max(8.0),
                    bh,
                    bh * 0.5,
                    accent,
                );
            } else if self.hovered == Some(UiHit::SelectTab(idx)) {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    r_sm,
                    hover_bg,
                );
            }

            let close_w = (20.0 * s).round() as i32;
            let close_r = Rect {
                x: rect.x + rect.w - close_w - (3.0 * s).round() as i32,
                y: rect.y + (2.0 * s).round() as i32,
                w: close_w,
                h: (rect.h - (4.0 * s).round() as i32).max(12),
            };
            if self.hovered == Some(UiHit::CloseTab(idx)) {
                canvas.fill_rounded_rect(
                    close_r.x as f32,
                    close_r.y as f32,
                    close_r.w as f32,
                    close_r.h as f32,
                    r_sm,
                    hover_bg,
                );
            }

            text.draw_text_ellipsized(
                canvas,
                title,
                rect.x + (9.0 * s).round() as i32,
                rect.y,
                (close_r.x - rect.x - (12.0 * s).round() as i32).max(16),
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: active,
                    color: if active { text_pri } else { text_sec },
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                "×",
                close_r.x,
                close_r.y,
                close_r.w,
                close_r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((close_r, UiHit::CloseTab(idx)));
            self.hit_zones.push((rect, UiHit::SelectTab(idx)));
            tx += rect.w + tgap;
        }

        let plus_r = Rect {
            x: tx + (2.0 * s).round() as i32,
            y: ty,
            w: plus_w,
            h: th,
        };
        if self.hovered == Some(UiHit::NewTab) {
            canvas.fill_rounded_rect(
                plus_r.x as f32,
                plus_r.y as f32,
                plus_r.w as f32,
                plus_r.h as f32,
                r_sm,
                hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "+",
            plus_r.x,
            plus_r.y,
            plus_r.w,
            plus_r.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: ui_sz * 1.1,
                bold: true,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((plus_r, UiHit::NewTab));

        // =====================================================================
        // 2. TOOLBAR: Nav + Breadcrumbs + View Mode & Action Buttons
        // =====================================================================
        let tb_y = tab_h;
        let tb_h = (38.0 * s).round() as i32;
        canvas.fill_rect_fast(0, tb_y, w, tb_h, surface);
        canvas.fill_rect_fast(0, tb_y + tb_h - line_t, w, line_t, border);

        let btn_h = (26.0 * s).round() as i32;
        let btn_y = tb_y + (tb_h - btn_h) / 2;
        let btn_gap = (5.0 * s).round() as i32;
        let mut lx = (8.0 * s).round() as i32;

        // Nav buttons: ← → ↑
        for (lbl, hit, enabled) in [
            ("←", UiHit::Back, can_back),
            ("→", UiHit::Forward, can_forward),
            ("↑", UiHit::Up, true),
        ] {
            let bw = (28.0 * s).round() as i32;
            let r = Rect {
                x: lx,
                y: btn_y,
                w: bw,
                h: btn_h,
            };
            if enabled && self.hovered.as_ref() == Some(&hit) {
                canvas.fill_rounded_rect(
                    r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg,
                );
            }
            text.draw_text(
                canvas,
                lbl,
                r.x,
                r.y,
                r.w,
                r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz,
                    bold: true,
                    color: if enabled { text_pri } else { text_mut },
                    align: TextAlign::Center,
                },
            );
            if enabled {
                self.hit_zones.push((r, hit));
            }
            lx += bw + btn_gap;
        }

        // Right-side toolbar actions (drawn right-to-left)
        let active_view_mode = panes
            .get(active_pane)
            .map(|p| p.view_mode)
            .unwrap_or(ViewMode::List);
        let mut rx = w - (8.0 * s).round() as i32;

        // Segmented View Mode toggle: [≡ Liste | ⊞ Icons]
        let seg_w_each = (46.0 * s).round() as i32;
        let seg_total_w = seg_w_each * 2;
        rx -= seg_total_w;
        let seg_bg_r = Rect {
            x: rx,
            y: btn_y,
            w: seg_total_w,
            h: btn_h,
        };
        canvas.fill_rounded_rect(
            seg_bg_r.x as f32,
            seg_bg_r.y as f32,
            seg_bg_r.w as f32,
            seg_bg_r.h as f32,
            r_sm,
            bg,
        );
        canvas.stroke_rounded_rect(
            seg_bg_r.x as f32,
            seg_bg_r.y as f32,
            seg_bg_r.w as f32,
            seg_bg_r.h as f32,
            r_sm,
            line_t as f32,
            border,
        );
        for (i, (lbl, mode)) in [
            (vexel_i18n::t("files.view_list"), ViewMode::List),
            (vexel_i18n::t("files.view_icons"), ViewMode::Icons),
        ]
        .into_iter()
        .enumerate()
        {
            let lbl = lbl.as_str();
            let sr = Rect {
                x: seg_bg_r.x + (i as i32) * seg_w_each,
                y: btn_y,
                w: seg_w_each,
                h: btn_h,
            };
            let hit = UiHit::SetViewMode(mode);
            let active = active_view_mode == mode;
            if active {
                canvas.fill_rounded_rect(
                    sr.x as f32 + 1.0,
                    sr.y as f32 + 1.0,
                    sr.w as f32 - 2.0,
                    sr.h as f32 - 2.0,
                    (r_sm - 1.0).max(2.0),
                    accent.with_alpha(54),
                );
                canvas.stroke_rounded_rect(
                    sr.x as f32 + 0.5,
                    sr.y as f32 + 0.5,
                    sr.w as f32 - 1.0,
                    sr.h as f32 - 1.0,
                    (r_sm - 0.5).max(2.0),
                    line_t as f32,
                    accent,
                );
            } else if self.hovered.as_ref() == Some(&hit) {
                canvas.fill_rounded_rect(
                    sr.x as f32 + 1.0,
                    sr.y as f32 + 1.0,
                    sr.w as f32 - 2.0,
                    sr.h as f32 - 2.0,
                    (r_sm - 1.0).max(2.0),
                    hover_bg,
                );
            }
            text.draw_text(
                canvas,
                lbl,
                sr.x,
                sr.y,
                sr.w,
                sr.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: (small_sz * 0.92).max(9.0),
                    bold: active,
                    color: if active { accent } else { text_sec },
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((sr, hit));
        }
        rx -= btn_gap;

        let right_btns: [(String, UiHit, bool); 5] = [
            (
                vexel_i18n::t("files.preview.btn"),
                UiHit::TogglePreview,
                self.preview_panel.is_some(),
            ),
            (
                vexel_i18n::t("files.split"),
                UiHit::ToggleDualPane,
                dual_pane,
            ),
            (".Dot".into(), UiHit::ToggleHidden, show_hidden),
            (
                vexel_i18n::t("files.btn_new_folder"),
                UiHit::NewFolder,
                false,
            ),
            (">_ Term".into(), UiHit::OpenTerminal, false),
        ];
        for (lbl, hit, active) in right_btns {
            let lbl = lbl.as_str();
            let tw = text
                .measure_width(
                    lbl,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: active,
                        color: text_pri,
                        align: TextAlign::Center,
                    },
                )
                .ceil() as i32;
            let bw = (tw + (14.0 * s).round() as i32).max((42.0 * s).round() as i32);
            rx -= bw;
            let r = Rect {
                x: rx,
                y: btn_y,
                w: bw,
                h: btn_h,
            };
            let bg_c = if active {
                accent.with_alpha(48)
            } else if self.hovered.as_ref() == Some(&hit) {
                hover_bg
            } else {
                bg
            };
            canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, bg_c);
            canvas.stroke_rounded_rect(
                r.x as f32,
                r.y as f32,
                r.w as f32,
                r.h as f32,
                r_sm,
                line_t as f32,
                if active { accent } else { border },
            );
            text.draw_text(
                canvas,
                lbl,
                r.x,
                r.y,
                r.w,
                r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: active,
                    color: if active { accent } else { text_pri },
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((r, hit));
            rx -= btn_gap;
        }

        // Breadcrumb / Path Bar between nav & right action buttons
        let crumb_x = lx + (4.0 * s).round() as i32;
        let crumb_w = (rx - crumb_x - (4.0 * s).round() as i32).max(100);
        let crumb_r = Rect {
            x: crumb_x,
            y: btn_y,
            w: crumb_w,
            h: btn_h,
        };
        canvas.fill_rounded_rect(
            crumb_r.x as f32,
            crumb_r.y as f32,
            crumb_r.w as f32,
            crumb_r.h as f32,
            r_sm,
            bg,
        );
        canvas.stroke_rounded_rect(
            crumb_r.x as f32,
            crumb_r.y as f32,
            crumb_r.w as f32,
            crumb_r.h as f32,
            r_sm,
            line_t as f32,
            if input_mode == InputMode::PathEdit {
                accent
            } else {
                border
            },
        );

        if input_mode == InputMode::PathEdit {
            let draw_res = input.render(
                canvas,
                text,
                crumb_r.x as f32,
                crumb_r.y as f32,
                crumb_r.w as f32,
                crumb_r.h as f32,
                s,
                theme,
                "",
                mono_sz,
                None,
            );
            self.inline_input_draw = Some(draw_res);
        } else if let Some(active_p) = panes.get(active_pane) {
            let mut cx = crumb_r.x + (6.0 * s).round() as i32;
            let max_cx = crumb_r.x + crumb_r.w - (8.0 * s).round() as i32;

            // Show SMB / NFS pill badge when browsing a mounted network share!
            if let Some(proto) = active_p.network_proto {
                let pill_w = (34.0 * s).round() as i32;
                let pill_h = (18.0 * s).round() as i32;
                let pill_y = crumb_r.y + (crumb_r.h - pill_h) / 2;
                let pill_col = match proto {
                    NetworkProtocol::Smb => info_col,
                    NetworkProtocol::Nfs => ok_col,
                };
                canvas.fill_rounded_rect(
                    cx as f32,
                    pill_y as f32,
                    pill_w as f32,
                    pill_h as f32,
                    (3.0 * s).clamp(2.0, 5.0),
                    pill_col.with_alpha(46),
                );
                text.draw_text(
                    canvas,
                    proto.badge(),
                    cx,
                    pill_y,
                    pill_w,
                    pill_h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_sz * 0.76).max(8.5),
                        bold: true,
                        color: pill_col,
                        align: TextAlign::Center,
                    },
                );
                cx += pill_w + (6.0 * s).round() as i32;
            }

            // Render clickable breadcrumb segments
            let mut segs: Vec<(String, PathBuf)> = Vec::new();
            let mut accum = PathBuf::new();
            let is_recent = crate::recent::is_recent(active_p.dir);
            if is_recent {
                segs.push((
                    vexel_i18n::t("files.place_recent"),
                    active_p.dir.to_path_buf(),
                ));
            }
            for comp in active_p.dir.components().filter(|_| !is_recent) {
                accum.push(comp.as_os_str());
                let lbl = match comp {
                    std::path::Component::RootDir => "/".to_string(),
                    _ => comp.as_os_str().to_string_lossy().into_owned(),
                };
                segs.push((lbl, accum.clone()));
            }
            let start_seg = segs.len().saturating_sub(6);
            for (i, (lbl, target_path)) in segs[start_seg..].iter().enumerate() {
                if i > 0 {
                    let sep_w = (12.0 * s).round() as i32;
                    if cx + sep_w >= max_cx {
                        break;
                    }
                    text.draw_text(
                        canvas,
                        "›",
                        cx,
                        crumb_r.y,
                        sep_w,
                        crumb_r.h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: small_sz,
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Center,
                        },
                    );
                    cx += sep_w;
                }
                let is_last = start_seg + i + 1 == segs.len();
                let seg_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: is_last,
                    color: if is_last { text_pri } else { text_sec },
                    align: TextAlign::Center,
                };
                let sw = (text.measure_width(lbl, seg_style).ceil() as i32
                    + (12.0 * s).round() as i32)
                    .min(max_cx - cx);
                if sw <= 12 {
                    break;
                }
                let sr = Rect {
                    x: cx,
                    y: crumb_r.y + (2.0 * s).round() as i32,
                    w: sw,
                    h: (crumb_r.h - (4.0 * s).round() as i32).max(14),
                };
                let hit = UiHit::Breadcrumb(target_path.clone());
                let is_drop_hov = drag_visual.is_some() && self.hovered.as_ref() == Some(&hit);
                if is_drop_hov {
                    canvas.fill_rounded_rect(
                        sr.x as f32,
                        sr.y as f32,
                        sr.w as f32,
                        sr.h as f32,
                        r_sm,
                        accent.with_alpha(55),
                    );
                    canvas.stroke_rounded_rect(
                        sr.x as f32,
                        sr.y as f32,
                        sr.w as f32,
                        sr.h as f32,
                        r_sm,
                        line_t as f32,
                        accent,
                    );
                } else if self.hovered.as_ref() == Some(&hit) {
                    canvas.fill_rounded_rect(
                        sr.x as f32,
                        sr.y as f32,
                        sr.w as f32,
                        sr.h as f32,
                        r_sm,
                        hover_bg,
                    );
                }
                text.draw_text(canvas, lbl, sr.x, sr.y, sr.w, sr.h, seg_style);
                self.hit_zones.push((sr, hit));
                cx += sw;
            }
            self.hit_zones.push((crumb_r, UiHit::FocusPathEdit));
        }

        // =====================================================================
        // 3. OPTIONAL INLINE INPUT BAR (Filter / Rename / New Folder / New File)
        // =====================================================================
        let mut body_y = tb_y + tb_h;
        if matches!(
            input_mode,
            InputMode::Filter
                | InputMode::RecursiveSearch
                | InputMode::NewFolder
                | InputMode::NewFile
                | InputMode::Rename
        ) {
            let bar_h = (32.0 * s).round() as i32;
            canvas.fill_rect_fast(0, body_y, w, bar_h, bar_bg);
            canvas.fill_rect_fast(0, body_y + bar_h - line_t, w, line_t, accent);
            let prompt = match input_mode {
                InputMode::Filter => vexel_i18n::t("files.input_filter"),
                InputMode::RecursiveSearch if self.search_content => {
                    vexel_i18n::t("files.search.input_content")
                }
                InputMode::RecursiveSearch => vexel_i18n::t("files.input_search"),
                InputMode::NewFolder => vexel_i18n::t("files.input_new_folder"),
                InputMode::NewFile => vexel_i18n::t("files.input_new_file"),
                InputMode::Rename => vexel_i18n::t("files.input_rename"),
                _ => String::new(),
            };
            let pw = (112.0 * s).round() as i32;
            text.draw_text(
                canvas,
                &prompt,
                (12.0 * s).round() as i32,
                body_y,
                pw,
                bar_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: accent,
                    align: TextAlign::Left,
                },
            );
            let inp_x = (14.0 * s) + pw as f32;
            let inp_w = (w as f32 - pw as f32 - 176.0 * s).max(80.0 * s);
            let inp_h = (bar_h as f32 - 6.0 * s).max(18.0 * s);
            let inp_y = body_y as f32 + (bar_h as f32 - inp_h) * 0.5;
            let draw_res = input.render(
                canvas, text, inp_x, inp_y, inp_w, inp_h, s, theme, "", mono_sz, None,
            );
            self.inline_input_draw = Some(draw_res);

            let inline_hint = vexel_i18n::t("ux.files_inline_hint");
            text.draw_text(
                canvas,
                &inline_hint,
                w - (155.0 * s).round() as i32,
                body_y,
                (145.0 * s).round() as i32,
                bar_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_sz * 0.90).max(9.0),
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Right,
                },
            );
            body_y += bar_h;
        }

        // =====================================================================
        // 4. STATUS BAR (BOTTOM)
        // =====================================================================
        let status_h = (26.0 * s).round() as i32;
        let status_y = h - status_h;
        canvas.fill_rect_fast(0, status_y, w, status_h, bar_bg);
        canvas.fill_rect_fast(0, status_y, w, line_t, border);

        let left_status = if let Some((label, _)) = job_status {
            label.to_string()
        } else if !status_msg.is_empty() {
            status_msg.to_string()
        } else if let Some(p) = panes.get(active_pane) {
            let dirs = p.entries.iter().filter(|e| e.is_dir).count();
            let files = p.entries.len().saturating_sub(dirs);
            let total_sz: u64 = p.entries.iter().map(|e| e.size).sum();
            let sel_info = if p.selected_set.len() > 1 {
                let sel_bytes: u64 = p
                    .selected_set
                    .iter()
                    .filter_map(|&i| p.entries.get(i))
                    .map(|e| e.size)
                    .sum();
                format!(
                    "  ·  {}",
                    vexel_i18n::tf(
                        "files.status.selected",
                        &[
                            ("count", &p.selected_set.len().to_string()),
                            ("size", &format_size(sel_bytes)),
                        ],
                    )
                )
            } else {
                p.selected_set
                    .iter()
                    .next()
                    .and_then(|&i| p.entries.get(i))
                    .map(|e| {
                        if e.is_dir {
                            format!("  ·  [{}]", e.name)
                        } else {
                            format!("  ·  {} ({})", e.name, format_size(e.size))
                        }
                    })
                    .unwrap_or_default()
            };
            let net_tag = p
                .network_proto
                .map(|pr| format!("[{}]  ", pr.badge()))
                .unwrap_or_default();
            let dirs_lbl = if dirs == 1 {
                vexel_i18n::t("files.unit_folder_one")
            } else {
                vexel_i18n::t("files.unit_folder_many")
            };
            let files_lbl = if files == 1 {
                vexel_i18n::t("files.unit_file_one")
            } else {
                vexel_i18n::t("files.unit_file_many")
            };
            let counts = format!(
                "{dirs} {dirs_lbl}, {files} {files_lbl} ({})",
                format_size(total_sz)
            );
            let git_tag = p
                .git
                .filter(|g| !g.branch.is_empty())
                .map(|g| format!("  ·  git {}", g.branch_label()))
                .unwrap_or_default();
            format!("{net_tag}{counts}{sel_info}{git_tag}")
        } else {
            String::new()
        };

        let right_status = match clipboard_desc {
            Some(cb) => format!(
                "{cb}  ·  {}",
                vexel_i18n::tf("files.status_free", &[("free", free_space_str)])
            ),
            None => vexel_i18n::tf("files.status_hints", &[("free", free_space_str)]),
        };
        let rs_w = (w as f32 * 0.48).round() as i32;
        let mut status_left_x = (10.0 * s).round() as i32;
        if let Some(elapsed) = busy_elapsed_secs {
            let sp_r = 5.5 * s;
            draw_spinner(
                canvas,
                status_left_x as f32 + sp_r + 1.0 * s,
                status_y as f32 + status_h as f32 * 0.5,
                sp_r,
                1.8 * s,
                elapsed,
                accent,
            );
            status_left_x += (18.0 * s).round() as i32;
        }
        if let Some((_, frac)) = job_status {
            // Progress along the top edge of the status bar + a cancel button.
            let bar_h = (3.0 * s).round().max(2.0) as i32;
            canvas.fill_rect_fast(0, status_y, w, bar_h, border);
            canvas.fill_rect_fast(
                0,
                status_y,
                ((w as f32) * frac.clamp(0.0, 1.0)).round() as i32,
                bar_h,
                accent,
            );
            let cancel_lbl = vexel_i18n::t("common.cancel");
            let cancel_style = TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (small_sz * 0.86).max(9.0),
                bold: true,
                color: err_col,
                align: TextAlign::Center,
            };
            let cw = text.measure_width(&cancel_lbl, cancel_style).ceil() as i32
                + (16.0 * s).round() as i32;
            let cr = Rect {
                x: status_left_x,
                y: status_y + (4.0 * s).round() as i32,
                w: cw,
                h: status_h - (7.0 * s).round() as i32,
            };
            canvas.fill_rounded_rect(
                cr.x as f32,
                cr.y as f32,
                cr.w as f32,
                cr.h as f32,
                r_sm,
                err_col.with_alpha(if self.hovered == Some(UiHit::CancelJobs) {
                    60
                } else {
                    28
                }),
            );
            text.draw_text(canvas, &cancel_lbl, cr.x, cr.y, cr.w, cr.h, cancel_style);
            self.hit_zones.push((cr, UiHit::CancelJobs));
            status_left_x += cw + (8.0 * s).round() as i32;
        }
        text.draw_text_ellipsized(
            canvas,
            &left_status,
            status_left_x,
            status_y,
            (w - rs_w - status_left_x - (14.0 * s).round() as i32).max(120),
            status_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (small_sz * 0.92).max(9.5),
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            &right_status,
            w - rs_w - (10.0 * s).round() as i32,
            status_y,
            rs_w,
            status_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (small_sz * 0.86).max(9.0),
                bold: false,
                color: text_mut,
                align: TextAlign::Right,
            },
        );

        // =====================================================================
        // 4b. FILE PICKER BAR (vexel-files --choose), above the status bar
        // =====================================================================
        let status_y = match chooser {
            None => status_y,
            Some(ch) => {
                let row_h = (48.0 * s).round() as i32;
                let extra = if ch.choices.is_empty() {
                    0
                } else {
                    (40.0 * s).round() as i32
                };
                let bar_h = row_h + extra;
                let y0 = status_y - bar_h;
                canvas.fill_rect_fast(0, y0, w, bar_h, surface);
                canvas.fill_rect_fast(0, y0, w, line_t, border);
                let pad = (12.0 * s).round() as i32;
                let gap = (8.0 * s).round() as i32;
                let btn_h = (30.0 * s).round() as i32;
                let accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
                let btn_style = |bold: bool, color: Color| TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold,
                    color,
                    align: TextAlign::Center,
                };
                let hovered = self.hovered.clone();
                // Buttons are laid out from the right: Accept, Cancel, filter.
                let mut rx = w - pad;
                let mut buttons: Vec<(String, UiHit, bool, bool)> = vec![
                    (
                        ch.accept_label.clone(),
                        UiHit::ChooserAccept,
                        true,
                        ch.accept_enabled,
                    ),
                    (
                        vexel_i18n::t("common.cancel"),
                        UiHit::ChooserCancel,
                        false,
                        true,
                    ),
                ];
                if let Some(f) = &ch.filter_label {
                    buttons.push((format!("{f} ▾"), UiHit::ChooserFilter, false, true));
                }
                let by = y0 + (row_h - btn_h) / 2;
                for (label, hit, primary, enabled) in buttons {
                    let tw = text
                        .measure_width(&label, btn_style(primary, text_pri))
                        .ceil() as i32;
                    let bw = (tw + (28.0 * s) as i32).max((96.0 * s) as i32);
                    rx -= bw;
                    let r = Rect {
                        x: rx,
                        y: by,
                        w: bw,
                        h: btn_h,
                    };
                    let hov = hovered.as_ref() == Some(&hit);
                    let (fill, fg) = match (primary, enabled) {
                        (true, true) => (
                            if hov { accent.with_alpha(230) } else { accent },
                            accent_txt,
                        ),
                        (true, false) => (accent.with_alpha(90), accent_txt.with_alpha(150)),
                        (false, _) => (if hov { hover_bg } else { bg }, text_pri),
                    };
                    canvas.fill_rounded_rect(
                        r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, fill,
                    );
                    if !primary {
                        canvas.stroke_rounded_rect(
                            r.x as f32,
                            r.y as f32,
                            r.w as f32,
                            r.h as f32,
                            r_sm,
                            line_t as f32,
                            border,
                        );
                    }
                    text.draw_text(canvas, &label, r.x, r.y, r.w, r.h, btn_style(primary, fg));
                    if enabled {
                        self.hit_zones.push((r, hit));
                    }
                    rx -= gap;
                }
                let left_w = (rx - pad - gap).max(80);
                if let Some(input) = ch.name {
                    let label = vexel_i18n::t("files.choose.name");
                    let label_style = TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: true,
                        color: text_sec,
                        align: TextAlign::Left,
                    };
                    let lw = text.measure_width(&label, label_style).ceil() as i32 + gap;
                    text.draw_text(canvas, &label, pad, y0, lw, row_h, label_style);
                    let iw = (left_w - lw).max(60);
                    input.focused = ch.name_focused;
                    let _ = input.render(
                        canvas,
                        text,
                        (pad + lw) as f32,
                        by as f32,
                        iw as f32,
                        btn_h as f32,
                        s,
                        theme,
                        "",
                        ui_sz,
                        None,
                    );
                    self.hit_zones.push((
                        Rect {
                            x: pad + lw,
                            y: by,
                            w: iw,
                            h: btn_h,
                        },
                        UiHit::ChooserName,
                    ));
                } else {
                    text.draw_text_ellipsized(
                        canvas,
                        &ch.summary,
                        pad,
                        y0,
                        left_w,
                        row_h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: ui_sz * 0.95,
                            bold: false,
                            color: text_sec,
                            align: TextAlign::Left,
                        },
                    );
                }
                // Second row: the app's options, as toggle / cycle buttons.
                let mut cx = pad;
                let cy = y0 + row_h + ((extra - btn_h) / 2).max(0) - (4.0 * s) as i32;
                for (i, c) in ch.choices.iter().enumerate() {
                    let tw = text.measure_width(c, btn_style(false, text_pri)).ceil() as i32;
                    let bw = tw + (24.0 * s) as i32;
                    if cx + bw > w - pad {
                        break;
                    }
                    let r = Rect {
                        x: cx,
                        y: cy,
                        w: bw,
                        h: btn_h,
                    };
                    let hit = UiHit::ChooserChoice(i);
                    let fill = if hovered.as_ref() == Some(&hit) {
                        hover_bg
                    } else {
                        bg
                    };
                    canvas.fill_rounded_rect(
                        r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, fill,
                    );
                    canvas.stroke_rounded_rect(
                        r.x as f32,
                        r.y as f32,
                        r.w as f32,
                        r.h as f32,
                        r_sm,
                        line_t as f32,
                        border,
                    );
                    text.draw_text(canvas, c, r.x, r.y, r.w, r.h, btn_style(false, text_pri));
                    self.hit_zones.push((r, hit));
                    cx += bw + gap;
                }
                y0
            }
        };

        // =====================================================================
        // 5. MAIN BODY: LEFT SIDEBAR (PLACES + NETZWERK) + 1 OR 2 FILE PANES
        // =====================================================================
        let body_h = (status_y - body_y).max(60);
        let sidebar_w = if w >= (680.0 * s) as i32 {
            (194.0 * s).round() as i32
        } else {
            0
        };

        if sidebar_w > 0 {
            canvas.fill_rect_fast(0, body_y, sidebar_w, body_h, bar_bg);
            canvas.fill_rect_fast(sidebar_w - line_t, body_y, line_t, body_h, border);

            let mut sy = body_y + (10.0 * s).round() as i32;
            let places_hdr = vexel_i18n::t("files.places_hdr");
            text.draw_text(
                canvas,
                &places_hdr,
                (12.0 * s).round() as i32,
                sy,
                sidebar_w - (20.0 * s).round() as i32,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_sz * 0.82).max(8.5),
                    bold: true,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            sy += (22.0 * s).round() as i32;

            let active_dir = panes.get(active_pane).map(|p| p.dir);
            let item_h = (28.0 * s).round() as i32;
            let badge_s = (20.0 * s).round() as i32;

            // The list scrolls if it does not fit; "+ Connect" stays below it.
            let list_y = sy;
            let btn_connect_h = (28.0 * s).round() as i32;
            let above_btn = status_y - btn_connect_h - (10.0 * s).round() as i32;
            let show_connect = above_btn - list_y >= item_h;
            let list_bottom = if show_connect { above_btn } else { status_y };
            let list_h = list_bottom - list_y;
            let proto_bw = (28.0 * s).round() as i32;
            let eject_w = (20.0 * s).round() as i32;
            let divider_y = (4.0 * s).round() as i32;
            let header_divider_y = (8.0 * s).round() as i32;
            let side_rows = sidebar::rows(
                places,
                net_mounts.len(),
                (0..net_bookmarks.len())
                    .filter(|&i| !net_mounts.iter().any(|m| net_bookmarks[i].matches_mount(m))),
                sidebar::Metrics {
                    entry: item_h + (2.0 * s).round() as i32,
                    header: (22.0 * s).round() as i32,
                    group_lead: divider_y + (6.0 * s).round() as i32,
                    header_lead: header_divider_y + (8.0 * s).round() as i32,
                },
            );
            let max_scroll = sidebar::max_scroll(&side_rows, list_h);
            let in_view = sidebar::visible(&side_rows, list_h, self.sidebar_scroll);
            self.sidebar_scroll = in_view.start;
            self.sidebar_max_scroll = max_scroll;
            self.sidebar_row_px = item_h as f32;
            self.sidebar_rect = Some(Rect {
                x: 0,
                y: body_y,
                w: sidebar_w,
                h: body_h,
            });
            if max_scroll > 0 {
                let sw = (4.0 * s).round().max(3.0);
                if let Some(sb) = ScrollbarMetrics::compute(
                    (sidebar_w - line_t) as f32 - sw - 1.0 * s,
                    list_y as f32,
                    sw,
                    list_h as f32,
                    side_rows.len(),
                    side_rows.len() - max_scroll,
                    self.sidebar_scroll,
                    24.0 * s,
                ) {
                    sb.render(
                        canvas,
                        self.hovered_scrollbar == Some(SIDEBAR_SCROLLBAR),
                        dragging_scrollbar == Some(SIDEBAR_SCROLLBAR),
                        theme,
                    );
                    self.scrollbars[SIDEBAR_SCROLLBAR] = Some(sb);
                }
            }

            for (row_idx, row) in side_rows[in_view].iter().enumerate() {
                if row_idx > 0 && row.lead > 0 {
                    let is_header = row.item == sidebar::Item::NetworkHeader;
                    let (inset, dy) = if is_header {
                        ((10.0 * s).round() as i32, header_divider_y)
                    } else {
                        ((12.0 * s).round() as i32, divider_y)
                    };
                    canvas.fill_rect_fast(inset, sy + dy, sidebar_w - inset * 2, line_t, border);
                    sy += row.lead;
                }
                let row_y = sy;
                sy += row.h;
                match row.item {
                    sidebar::Item::Place(place_idx) => {
                        let place = &places[place_idx];
                        let r = Rect {
                            x: (6.0 * s).round() as i32,
                            y: row_y,
                            w: sidebar_w - (12.0 * s).round() as i32,
                            h: item_h,
                        };
                        let is_cur =
                            !place.path.as_os_str().is_empty() && active_dir == Some(&place.path);
                        let (hit, side_hit, dim) = match place.kind {
                            PlaceKind::Drive {
                                idx,
                                mounted,
                                can_eject,
                            } => (
                                if mounted {
                                    UiHit::Sidebar(place.path.clone())
                                } else {
                                    UiHit::MountDrive(idx)
                                },
                                (mounted || can_eject).then_some(UiHit::EjectDrive(idx)),
                                !mounted,
                            ),
                            PlaceKind::Bookmark { missing } => {
                                (UiHit::Sidebar(place.path.clone()), None, missing)
                            }
                            _ => (UiHit::Sidebar(place.path.clone()), None, false),
                        };
                        let is_drop_hov =
                            drag_visual.is_some() && self.hovered.as_ref() == Some(&hit);
                        if is_drop_hov {
                            canvas.fill_rounded_rect(
                                r.x as f32,
                                r.y as f32,
                                r.w as f32,
                                r.h as f32,
                                r_sm,
                                accent.with_alpha(55),
                            );
                            canvas.stroke_rounded_rect(
                                r.x as f32,
                                r.y as f32,
                                r.w as f32,
                                r.h as f32,
                                r_sm,
                                line_t as f32,
                                accent,
                            );
                        } else if is_cur {
                            canvas.fill_rounded_rect(
                                r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, sel_bg,
                            );
                        } else if self.hovered.as_ref() == Some(&hit) {
                            canvas.fill_rounded_rect(
                                r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg,
                            );
                        }

                        let bx = r.x + (6.0 * s).round() as i32;
                        let by = r.y + (r.h - badge_s) / 2;
                        let icon_col = if is_cur {
                            accent
                        } else if dim {
                            text_mut
                        } else {
                            text_sec
                        };
                        if !draw_sidebar_place_icon(
                            canvas,
                            &place.badge,
                            bx as f32,
                            by as f32,
                            badge_s as f32,
                            icon_col,
                            s,
                        ) {
                            canvas.fill_rounded_rect(
                                bx as f32,
                                by as f32,
                                badge_s as f32,
                                badge_s as f32,
                                (3.0 * s).clamp(2.0, 6.0),
                                if is_cur { accent } else { surface },
                            );
                            text.draw_text(
                                canvas,
                                &place.badge,
                                bx,
                                by,
                                badge_s,
                                badge_s,
                                TextStyle {
                                    font_family: Some(&mono_font),
                                    monospace: true,
                                    size: (small_sz * 0.76).max(8.5),
                                    bold: true,
                                    color: if is_cur { accent_txt } else { accent },
                                    align: TextAlign::Center,
                                },
                            );
                        }
                        let mut label_w = r.w - badge_s - (20.0 * s).round() as i32;
                        let mut right_edge = r.x + r.w - (8.0 * s).round() as i32;
                        if let Some(side) = side_hit {
                            let ew = (22.0 * s).round() as i32;
                            let er = Rect {
                                x: r.x + r.w - ew - (3.0 * s).round() as i32,
                                y: r.y + (3.0 * s).round() as i32,
                                w: ew,
                                h: (r.h - (6.0 * s).round() as i32).max(14),
                            };
                            let hov = self.hovered.as_ref() == Some(&side);
                            if hov {
                                canvas.fill_rounded_rect(
                                    er.x as f32,
                                    er.y as f32,
                                    er.w as f32,
                                    er.h as f32,
                                    r_sm,
                                    err_col.with_alpha(45),
                                );
                            }
                            text.draw_text(
                                canvas,
                                "⏏",
                                er.x,
                                er.y,
                                er.w,
                                er.h,
                                TextStyle {
                                    font_family: Some(&ui_font),
                                    monospace: false,
                                    size: (small_sz * 0.88).max(9.0),
                                    bold: false,
                                    color: if hov { err_col } else { text_mut },
                                    align: TextAlign::Center,
                                },
                            );
                            self.hit_zones.push((er, side));
                            label_w -= ew;
                            right_edge = er.x - (4.0 * s).round() as i32;
                        }
                        if let Some(detail) = place.detail.as_deref() {
                            let dstyle = TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (small_sz * 0.80).max(8.5),
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Right,
                            };
                            let dw = text.measure_width(detail, dstyle).ceil() as i32;
                            text.draw_text(canvas, detail, right_edge - dw, r.y, dw, r.h, dstyle);
                            label_w -= dw + (6.0 * s).round() as i32;
                        }
                        text.draw_text_ellipsized(
                            canvas,
                            &place.label,
                            bx + badge_s + (8.0 * s).round() as i32,
                            r.y,
                            label_w,
                            r.h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: small_sz,
                                bold: is_cur,
                                color: if is_cur {
                                    text_pri
                                } else if dim {
                                    text_mut
                                } else {
                                    text_sec
                                },
                                align: TextAlign::Left,
                            },
                        );
                        self.hit_zones.push((r, hit));
                    }
                    sidebar::Item::NetworkHeader => {
                        let net_hdr = vexel_i18n::t("files.network_hdr");
                        text.draw_text(
                            canvas,
                            &net_hdr,
                            (12.0 * s).round() as i32,
                            row_y,
                            sidebar_w - (20.0 * s).round() as i32,
                            (18.0 * s).round() as i32,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (small_sz * 0.80).max(8.5),
                                bold: true,
                                color: text_mut,
                                align: TextAlign::Left,
                            },
                        );
                    }
                    sidebar::Item::Mount(m_idx) => {
                        let mnt = &net_mounts[m_idx];
                        let r = Rect {
                            x: (6.0 * s).round() as i32,
                            y: row_y,
                            w: sidebar_w - (12.0 * s).round() as i32,
                            h: item_h,
                        };
                        let is_cur = active_dir
                            .map(|d| d.starts_with(&mnt.mount_point))
                            .unwrap_or(false);
                        let row_hit = UiHit::Sidebar(mnt.mount_point.clone());
                        let eject_hit = UiHit::UnmountNetwork(m_idx);
                        let eject_r = Rect {
                            x: r.x + r.w - eject_w - (3.0 * s).round() as i32,
                            y: r.y + (3.0 * s).round() as i32,
                            w: eject_w,
                            h: (r.h - (6.0 * s).round() as i32).max(14),
                        };

                        if is_cur {
                            canvas.fill_rounded_rect(
                                r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, sel_bg,
                            );
                        } else if self.hovered.as_ref() == Some(&row_hit) {
                            canvas.fill_rounded_rect(
                                r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg,
                            );
                        }

                        let bx = r.x + (5.0 * s).round() as i32;
                        let by = r.y + (r.h - (18.0 * s).round() as i32) / 2;
                        let pcol = match mnt.protocol {
                            NetworkProtocol::Smb => info_col,
                            NetworkProtocol::Nfs => ok_col,
                        };
                        canvas.fill_rounded_rect(
                            bx as f32,
                            by as f32,
                            proto_bw as f32,
                            (18.0 * s).round(),
                            (3.0 * s).clamp(2.0, 5.0),
                            pcol.with_alpha(if is_cur { 95 } else { 42 }),
                        );
                        text.draw_text(
                            canvas,
                            mnt.protocol.badge(),
                            bx,
                            by,
                            proto_bw,
                            (18.0 * s).round() as i32,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (small_sz * 0.72).max(8.0),
                                bold: true,
                                color: pcol,
                                align: TextAlign::Center,
                            },
                        );

                        // Small green connected dot
                        let dot_sz = (5.0 * s).round().max(4.0);
                        canvas.fill_rounded_rect(
                            (bx + proto_bw - dot_sz as i32 + 1) as f32,
                            (by - 1) as f32,
                            dot_sz,
                            dot_sz,
                            dot_sz * 0.5,
                            ok_col,
                        );

                        text.draw_text_ellipsized(
                            canvas,
                            &mnt.label,
                            bx + proto_bw + (6.0 * s).round() as i32,
                            r.y,
                            (eject_r.x - (bx + proto_bw + (8.0 * s).round() as i32)).max(24),
                            r.h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: (small_sz * 0.94).max(9.0),
                                bold: is_cur,
                                color: if is_cur { text_pri } else { text_sec },
                                align: TextAlign::Left,
                            },
                        );

                        if self.hovered.as_ref() == Some(&eject_hit) {
                            canvas.fill_rounded_rect(
                                eject_r.x as f32,
                                eject_r.y as f32,
                                eject_r.w as f32,
                                eject_r.h as f32,
                                r_sm,
                                err_col.with_alpha(45),
                            );
                        }
                        text.draw_text(
                            canvas,
                            "⏏",
                            eject_r.x,
                            eject_r.y,
                            eject_r.w,
                            eject_r.h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: (small_sz * 0.88).max(9.0),
                                bold: false,
                                color: if self.hovered.as_ref() == Some(&eject_hit) {
                                    err_col
                                } else {
                                    text_mut
                                },
                                align: TextAlign::Center,
                            },
                        );

                        self.hit_zones.push((eject_r, eject_hit));
                        self.hit_zones.push((r, row_hit));
                    }
                    sidebar::Item::Saved(b_idx) => {
                        let bm = &net_bookmarks[b_idx];
                        let r = Rect {
                            x: (6.0 * s).round() as i32,
                            y: row_y,
                            w: sidebar_w - (12.0 * s).round() as i32,
                            h: item_h,
                        };
                        let row_hit = UiHit::ConnectBookmark(b_idx);
                        let rm_hit = UiHit::RemoveBookmark(b_idx);
                        let rm_r = Rect {
                            x: r.x + r.w - eject_w - (3.0 * s).round() as i32,
                            y: r.y + (3.0 * s).round() as i32,
                            w: eject_w,
                            h: (r.h - (6.0 * s).round() as i32).max(14),
                        };

                        if self.hovered.as_ref() == Some(&row_hit) {
                            canvas.fill_rounded_rect(
                                r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg,
                            );
                        }

                        let bx = r.x + (5.0 * s).round() as i32;
                        let by = r.y + (r.h - (18.0 * s).round() as i32) / 2;
                        canvas.fill_rounded_rect(
                            bx as f32,
                            by as f32,
                            proto_bw as f32,
                            (18.0 * s).round(),
                            (3.0 * s).clamp(2.0, 5.0),
                            surface,
                        );
                        text.draw_text(
                            canvas,
                            bm.protocol.badge(),
                            bx,
                            by,
                            proto_bw,
                            (18.0 * s).round() as i32,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (small_sz * 0.72).max(8.0),
                                bold: true,
                                color: text_mut,
                                align: TextAlign::Center,
                            },
                        );
                        text.draw_text_ellipsized(
                            canvas,
                            &bm.label,
                            bx + proto_bw + (6.0 * s).round() as i32,
                            r.y,
                            (rm_r.x - (bx + proto_bw + (8.0 * s).round() as i32)).max(24),
                            r.h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: (small_sz * 0.94).max(9.0),
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Left,
                            },
                        );
                        if self.hovered.as_ref() == Some(&rm_hit) {
                            canvas.fill_rounded_rect(
                                rm_r.x as f32,
                                rm_r.y as f32,
                                rm_r.w as f32,
                                rm_r.h as f32,
                                r_sm,
                                err_col.with_alpha(40),
                            );
                        }
                        text.draw_text(
                            canvas,
                            "×",
                            rm_r.x,
                            rm_r.y,
                            rm_r.w,
                            rm_r.h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: small_sz,
                                bold: false,
                                color: if self.hovered.as_ref() == Some(&rm_hit) {
                                    err_col
                                } else {
                                    text_mut.with_alpha(150)
                                },
                                align: TextAlign::Center,
                            },
                        );

                        self.hit_zones.push((rm_r, rm_hit));
                        self.hit_zones.push((r, row_hit));
                    }
                }
            }

            if show_connect {
                // "+ Verbinden..." action button
                let conn_r = Rect {
                    x: (8.0 * s).round() as i32,
                    y: (sy + (4.0 * s).round() as i32)
                        .min(status_y - btn_connect_h - (6.0 * s).round() as i32),
                    w: sidebar_w - (16.0 * s).round() as i32,
                    h: btn_connect_h,
                };
                let conn_hit = UiHit::OpenNetworkDialog;
                let conn_hov = self.hovered.as_ref() == Some(&conn_hit);
                canvas.fill_rounded_rect(
                    conn_r.x as f32,
                    conn_r.y as f32,
                    conn_r.w as f32,
                    conn_r.h as f32,
                    r_sm,
                    if conn_hov {
                        accent.with_alpha(44)
                    } else {
                        surface
                    },
                );
                canvas.stroke_rounded_rect(
                    conn_r.x as f32,
                    conn_r.y as f32,
                    conn_r.w as f32,
                    conn_r.h as f32,
                    r_sm,
                    line_t as f32,
                    if conn_hov { accent } else { border },
                );
                let conn_btn = vexel_i18n::t("files.connect_btn");
                text.draw_text(
                    canvas,
                    &conn_btn,
                    conn_r.x,
                    conn_r.y,
                    conn_r.w,
                    conn_r.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 0.94).max(9.0),
                        bold: true,
                        color: if conn_hov { accent } else { text_sec },
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((conn_r, conn_hit));
            }
        }

        // =====================================================================
        // 6. FILE PANES (LIST VIEW WITH THUMBNAILS OR ICON GRID VIEW)
        // =====================================================================
        let panes_x = sidebar_w;
        let panel = self.preview_panel.clone();
        let panel_w = if panel.is_some() && w - sidebar_w >= (720.0 * s) as i32 {
            (300.0 * s).round() as i32
        } else {
            0
        };
        let panes_total_w = (w - panes_x - panel_w).max(160);

        if let (Some(panel), true) = (panel.as_ref(), panel_w > 0) {
            use crate::preview::Content;
            let x0 = w - panel_w;
            let body_h = (status_y - body_y).max(60);
            canvas.fill_rect_fast(x0, body_y, panel_w, body_h, bar_bg);
            canvas.fill_rect_fast(x0, body_y, line_t, body_h, border);
            let pad = (14.0 * s).round() as i32;
            let ix = x0 + pad;
            let iw = panel_w - 2 * pad;
            let box_h = (220.0 * s).round() as i32;
            let mut y = body_y + pad;
            let content = panel.preview.as_ref().and_then(|p| p.content());
            match content {
                Some(Content::Image(img)) => {
                    draw_thumb_in_box(canvas, img, ix, y, iw, box_h, r_sm, border, line_t as f32);
                }
                Some(Content::Text { text: body, .. }) => {
                    canvas.fill_rounded_rect(
                        ix as f32,
                        y as f32,
                        iw as f32,
                        box_h as f32,
                        r_sm,
                        surface,
                    );
                    let lh = (15.0 * s).round() as i32;
                    let mut ly = y + (6.0 * s) as i32;
                    for line in body.lines() {
                        if ly + lh > y + box_h - (4.0 * s) as i32 {
                            break;
                        }
                        let shown: String = line.chars().take(200).collect();
                        text.draw_text_ellipsized(
                            canvas,
                            &shown,
                            ix + (8.0 * s) as i32,
                            ly,
                            iw - (16.0 * s) as i32,
                            lh,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (mono_sz * 0.80).max(8.5),
                                bold: false,
                                color: text_sec,
                                align: TextAlign::Left,
                            },
                        );
                        ly += lh;
                    }
                }
                _ if panel.is_dir => {
                    let fw = (120.0 * s).round() as i32;
                    let fh = (96.0 * s).round() as i32;
                    draw_folder_icon(
                        canvas,
                        ix + (iw - fw) / 2,
                        y + (box_h - fh) / 2,
                        fw,
                        fh,
                        folder_col,
                        s,
                    );
                }
                _ => {
                    let bw = (110.0 * s).round() as i32;
                    let bh = (130.0 * s).round() as i32;
                    let bx = ix + (iw - bw) / 2;
                    let by = y + (box_h - bh) / 2;
                    canvas.fill_rounded_rect(
                        bx as f32,
                        by as f32,
                        bw as f32,
                        bh as f32,
                        (10.0 * s).round(),
                        surface,
                    );
                    canvas.stroke_rounded_rect(
                        bx as f32,
                        by as f32,
                        bw as f32,
                        bh as f32,
                        (10.0 * s).round(),
                        line_t as f32,
                        border,
                    );
                    text.draw_text(
                        canvas,
                        &panel.badge,
                        bx,
                        by,
                        bw,
                        bh,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: ui_sz * 1.3,
                            bold: true,
                            color: accent,
                            align: TextAlign::Center,
                        },
                    );
                }
            }
            y += box_h + (12.0 * s).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                &panel.name,
                ix,
                y,
                iw,
                (24.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            y += (30.0 * s).round() as i32;
            let row_h = (21.0 * s).round() as i32;
            let label_w = (iw as f32 * 0.38) as i32;
            for (label, value) in &panel.fields {
                if y + row_h > status_y - pad {
                    break;
                }
                text.draw_text_ellipsized(
                    canvas,
                    label,
                    ix,
                    y,
                    label_w - (6.0 * s) as i32,
                    row_h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz * 0.92,
                        bold: false,
                        color: text_mut,
                        align: TextAlign::Left,
                    },
                );
                text.draw_text_ellipsized(
                    canvas,
                    value,
                    ix + label_w,
                    y,
                    iw - label_w,
                    row_h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz * 0.92,
                        bold: false,
                        color: text_sec,
                        align: TextAlign::Left,
                    },
                );
                y += row_h;
            }
        }
        let pane_count = if dual_pane { panes.len().min(2) } else { 1 };
        let pane_w = panes_total_w / pane_count as i32;
        let hdr_h = (26.0 * s).round() as i32;

        for (p_idx, pane) in panes.iter().take(pane_count).enumerate() {
            let px = panes_x + (p_idx as i32) * pane_w;
            let pw = if p_idx + 1 == pane_count {
                panes_total_w - (p_idx as i32) * pane_w
            } else {
                pane_w
            };
            let pane_rect = Rect {
                x: px,
                y: body_y,
                w: pw,
                h: body_h,
            };
            self.pane_rects[p_idx] = Some(pane_rect);
            let is_active_pane = p_idx == active_pane;
            let is_remote = pane.network_proto.is_some();

            if p_idx > 0 {
                canvas.fill_rect_fast(px, body_y, line_t, body_h, border);
            }

            // List view: column headers (click sorts). Icon view: a strip with the
            // pane's folder name (dual pane) and compact sort keys on the right.
            let show_col_header = pane.view_mode == ViewMode::List;
            let top_hdr_h = hdr_h;

            let mod_w = if pw >= (520.0 * s) as i32 {
                (132.0 * s).round() as i32
            } else {
                0
            };
            let kind_w = if pw >= (400.0 * s) as i32 {
                (76.0 * s).round() as i32
            } else {
                0
            };
            let size_w = (84.0 * s).round() as i32;
            let sb_w = (10.0 * s).round() as i32;
            let name_w = (pw - size_w - kind_w - mod_w - sb_w - (12.0 * s).round() as i32).max(90);

            if show_col_header {
                // Column / Sort Header Row (List view only)
                canvas.fill_rect_fast(px, body_y, pw, hdr_h, surface);
                if dual_pane && is_active_pane {
                    canvas.fill_rect_fast(
                        px,
                        body_y,
                        pw,
                        (2.0 * s).round().max(2.0) as i32,
                        accent,
                    );
                }
                canvas.fill_rect_fast(
                    px,
                    body_y + hdr_h - line_t,
                    pw,
                    line_t,
                    if dual_pane && is_active_pane {
                        accent
                    } else {
                        border
                    },
                );

                let arrow = if pane.sort_asc { " ▲" } else { " ▼" };
                let cols: [(SortColumn, String, i32, i32, TextAlign); 4] = [
                    (
                        SortColumn::Name,
                        vexel_i18n::t("files.col_name"),
                        px + (10.0 * s).round() as i32,
                        name_w,
                        TextAlign::Left,
                    ),
                    (
                        SortColumn::Size,
                        vexel_i18n::t("files.col_size"),
                        px + (10.0 * s).round() as i32 + name_w,
                        size_w,
                        TextAlign::Right,
                    ),
                    (
                        SortColumn::Kind,
                        vexel_i18n::t("files.col_type"),
                        px + (10.0 * s).round() as i32 + name_w + size_w,
                        kind_w,
                        TextAlign::Center,
                    ),
                    (
                        SortColumn::Modified,
                        vexel_i18n::t("files.col_modified"),
                        px + (10.0 * s).round() as i32 + name_w + size_w + kind_w,
                        mod_w,
                        TextAlign::Right,
                    ),
                ];

                for (col_id, label, cx, cw, align) in cols {
                    if cw <= 0 {
                        continue;
                    }
                    let r = Rect {
                        x: cx,
                        y: body_y,
                        w: cw,
                        h: hdr_h,
                    };
                    let hit = UiHit::SortBy(p_idx, col_id);
                    if self.hovered.as_ref() == Some(&hit) {
                        canvas.fill_rounded_rect(
                            r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg,
                        );
                    }
                    let txt = if pane.sort_col == col_id {
                        format!("{label}{arrow}")
                    } else {
                        label.to_string()
                    };
                    text.draw_text(
                        canvas,
                        &txt,
                        r.x + (4.0 * s).round() as i32,
                        r.y,
                        (r.w - (8.0 * s).round() as i32).max(12),
                        r.h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: (small_sz * 0.92).max(9.5),
                            bold: pane.sort_col == col_id,
                            color: if pane.sort_col == col_id {
                                accent
                            } else {
                                text_sec
                            },
                            align,
                        },
                    );
                    self.hit_zones.push((r, hit));
                }
            } else {
                // Icon view: folder name (dual pane) + compact sort keys.
                canvas.fill_rect_fast(px, body_y, pw, hdr_h, surface);
                let accent_edge = dual_pane && is_active_pane;
                if accent_edge {
                    canvas.fill_rect_fast(
                        px,
                        body_y,
                        pw,
                        (2.0 * s).round().max(2.0) as i32,
                        accent,
                    );
                }
                canvas.fill_rect_fast(
                    px,
                    body_y + hdr_h - line_t,
                    pw,
                    line_t,
                    if accent_edge { accent } else { border },
                );

                let chip_style = |active: bool| TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: (small_sz * 0.92).max(9.5),
                    bold: active,
                    color: if active { accent } else { text_sec },
                    align: TextAlign::Center,
                };
                let arrow = if pane.sort_asc { " ▲" } else { " ▼" };
                let keys: [(SortColumn, &str); 4] = [
                    (SortColumn::Name, "files.col_name"),
                    (SortColumn::Size, "files.col_size"),
                    (SortColumn::Kind, "files.col_type"),
                    (SortColumn::Modified, "files.col_modified"),
                ];
                let chip_pad = (8.0 * s).round() as i32;
                let chips: Vec<(SortColumn, String, i32)> = keys
                    .iter()
                    .map(|&(col_id, key)| {
                        let active = pane.sort_col == col_id;
                        let label = if active {
                            format!("{}{arrow}", vexel_i18n::t(key))
                        } else {
                            vexel_i18n::t(key)
                        };
                        let w = text.measure_width(&label, chip_style(active)).ceil() as i32
                            + 2 * chip_pad;
                        (col_id, label, w)
                    })
                    .collect();
                let edge = (6.0 * s).round() as i32;
                let chips_w: i32 = chips.iter().map(|c| c.2).sum();
                // Narrow pane: keep the sort keys, drop the folder name first.
                let mut cx = (px + pw - edge - chips_w).max(px + edge);
                let label_room = cx - px - (16.0 * s).round() as i32;
                if dual_pane && label_room > (40.0 * s) as i32 {
                    let pane_label = pane
                        .dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|n| !n.is_empty())
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| pane.dir.to_string_lossy().into_owned());
                    text.draw_text_ellipsized(
                        canvas,
                        &pane_label,
                        px + (10.0 * s).round() as i32,
                        body_y,
                        label_room,
                        hdr_h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: (small_sz * 0.92).max(9.5),
                            bold: is_active_pane,
                            color: if is_active_pane { accent } else { text_sec },
                            align: TextAlign::Left,
                        },
                    );
                }
                let chip_h = (hdr_h - (6.0 * s).round() as i32).max(12);
                let chip_y = body_y + (hdr_h - chip_h) / 2;
                for (col_id, label, cw) in chips {
                    if cx + cw > px + pw {
                        break;
                    }
                    let r = Rect {
                        x: cx,
                        y: chip_y,
                        w: cw,
                        h: chip_h,
                    };
                    let hit = UiHit::SortBy(p_idx, col_id);
                    if self.hovered.as_ref() == Some(&hit) {
                        canvas.fill_rounded_rect(
                            r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg,
                        );
                    }
                    text.draw_text(
                        canvas,
                        &label,
                        r.x,
                        body_y,
                        r.w,
                        hdr_h,
                        chip_style(pane.sort_col == col_id),
                    );
                    self.hit_zones.push((r, hit));
                    cx += cw;
                }
            }

            let mut list_y = body_y + top_hdr_h;
            let mut list_h = (body_h - top_hdr_h).max(20);

            if let Some(banner) = pane.banner {
                let bh = (36.0 * s).round() as i32;
                canvas.fill_rect_fast(px, list_y, pw, bh, accent.with_alpha(22));
                canvas.fill_rect_fast(px, list_y + bh - line_t, pw, line_t, border);
                let btn_h = (26.0 * s).round() as i32;
                let pad = (10.0 * s).round() as i32;
                let mut bx = px + pw - pad;
                for (id, label, danger) in banner.buttons.iter().rev() {
                    let style = TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: true,
                        color: if *danger { err_col } else { text_pri },
                        align: TextAlign::Center,
                    };
                    let bw = text.measure_width(label, style).ceil() as i32 + (22.0 * s) as i32;
                    bx -= bw;
                    let r = Rect {
                        x: bx,
                        y: list_y + (bh - btn_h) / 2,
                        w: bw,
                        h: btn_h,
                    };
                    let hit = UiHit::Banner(p_idx, *id);
                    let hov = self.hovered.as_ref() == Some(&hit);
                    let fill = match (*danger, hov) {
                        (true, true) => err_col.with_alpha(60),
                        (true, false) => err_col.with_alpha(26),
                        (false, true) => hover_bg,
                        (false, false) => surface,
                    };
                    canvas.fill_rounded_rect(
                        r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, fill,
                    );
                    canvas.stroke_rounded_rect(
                        r.x as f32,
                        r.y as f32,
                        r.w as f32,
                        r.h as f32,
                        r_sm,
                        line_t as f32,
                        if *danger {
                            err_col.with_alpha(120)
                        } else {
                            border
                        },
                    );
                    text.draw_text(canvas, label, r.x, r.y, r.w, r.h, style);
                    self.hit_zones.push((r, hit));
                    bx -= (8.0 * s).round() as i32;
                }
                text.draw_text_ellipsized(
                    canvas,
                    &banner.text,
                    px + pad + (4.0 * s) as i32,
                    list_y,
                    (bx - px - 2 * pad).max(20),
                    bh,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: false,
                        color: text_sec,
                        align: TextAlign::Left,
                    },
                );
                list_y += bh;
                list_h = (list_h - bh).max(20);
            }

            if let Some(err) = pane.error {
                self.grid_cols_per_pane[p_idx] = 1;
                self.visible_rows_per_pane[p_idx] = 1;
                text.draw_text(
                    canvas,
                    err,
                    px + (16.0 * s).round() as i32,
                    list_y + (20.0 * s).round() as i32,
                    pw - (32.0 * s).round() as i32,
                    (32.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: ui_sz,
                        bold: false,
                        color: err_col,
                        align: TextAlign::Center,
                    },
                );
            } else if pane.entries.is_empty() {
                self.grid_cols_per_pane[p_idx] = 1;
                self.visible_rows_per_pane[p_idx] = 1;
                let empty_lbl = if !pane.filter.is_empty() {
                    vexel_i18n::t("files.no_filter_matches")
                } else {
                    vexel_i18n::t("files.folder_empty")
                };
                text.draw_text(
                    canvas,
                    &empty_lbl,
                    px + (16.0 * s).round() as i32,
                    list_y + (24.0 * s).round() as i32,
                    pw - (32.0 * s).round() as i32,
                    (32.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: ui_sz,
                        bold: false,
                        color: text_mut,
                        align: TextAlign::Center,
                    },
                );
            } else if pane.view_mode == ViewMode::List {
                // -------------------------------------------------------------
                // LIST VIEW (WITH SMALL ASYNC IMAGE THUMBNAILS + MINI FOLDERS)
                // -------------------------------------------------------------
                let row_h = (30.0 * s).round() as i32;
                let vis_rows = (list_h / row_h.max(1)).max(1) as usize;
                self.grid_cols_per_pane[p_idx] = 1;
                self.visible_rows_per_pane[p_idx] = vis_rows;
                self.row_px_per_pane[p_idx] = row_h as f32;

                let slot_w = (32.0 * s).round() as i32;
                let slot_h = (22.0 * s).round() as i32;
                let badge_h = (18.0 * s).round() as i32;

                // Prefetch 2 rows beyond visible range for silky scrolling
                let end_prefetch = (pane.scroll + vis_rows + 2).min(pane.entries.len());
                for vis_i in 0..vis_rows {
                    let e_idx = pane.scroll + vis_i;
                    let Some(entry) = pane.entries.get(e_idx) else {
                        break;
                    };
                    let ry = list_y + (vis_i as i32) * row_h;
                    if ry + row_h > status_y {
                        break;
                    }
                    let row_r = Rect {
                        x: px + (4.0 * s).round() as i32,
                        y: ry,
                        w: pw - sb_w - (6.0 * s).round() as i32,
                        h: row_h,
                    };
                    let hit = UiHit::PaneRow(p_idx, e_idx);
                    let is_sel = pane.selected_set.contains(&e_idx);
                    let is_hov = self.hovered.as_ref() == Some(&hit);
                    let is_drop_dir = drag_visual.is_some() && is_hov && entry.is_dir;

                    if is_drop_dir {
                        canvas.fill_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            accent.with_alpha(64),
                        );
                        canvas.stroke_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            line_t as f32,
                            accent,
                        );
                    } else if is_sel {
                        canvas.fill_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            if is_active_pane { sel_bg } else { hover_bg },
                        );
                    } else if is_hov {
                        canvas.fill_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            hover_bg,
                        );
                    } else if vis_i % 2 == 1 {
                        canvas.fill_rect_fast(row_r.x, row_r.y, row_r.w, row_r.h, row_alt);
                    }
                    if is_active_pane && e_idx == pane.selected && !is_sel && !is_drop_dir {
                        // Keyboard focus on an entry that is not selected.
                        canvas.stroke_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            line_t as f32,
                            accent.with_alpha(120),
                        );
                    }

                    let badge_col = kind_color(
                        entry.kind, accent, folder_col, ok_col, err_col, info_col, text_sec,
                        is_light,
                    );
                    let bx = px + (10.0 * s).round() as i32;

                    let mut drew_thumb = false;
                    if thumbnails_enabled && !entry.is_dir && can_thumbnail(&entry.name) {
                        let key = ThumbKey {
                            path: entry.path.clone(),
                            size: entry.size,
                            modified_secs: entry.modified_secs,
                        };
                        if let Some(t) = thumbs.get(&key) {
                            let ty_slot = ry + (row_h - slot_h) / 2;
                            draw_thumb_in_box(
                                canvas,
                                &t.small,
                                bx,
                                ty_slot,
                                slot_w,
                                slot_h,
                                (3.0 * s).clamp(2.0, 5.0),
                                border,
                                line_t as f32,
                            );
                            drew_thumb = true;
                        } else {
                            self.visible_thumb_requests.push((key, is_remote));
                        }
                    }

                    if !drew_thumb {
                        if entry.is_dir {
                            let fy = ry + (row_h - slot_h) / 2;
                            draw_folder_icon(
                                canvas,
                                bx + (4.0 * s).round() as i32,
                                fy + (2.0 * s).round() as i32,
                                slot_w - (8.0 * s).round() as i32,
                                slot_h - (4.0 * s).round() as i32,
                                folder_col,
                                s,
                            );
                        } else {
                            let by = ry + (row_h - badge_h) / 2;
                            canvas.fill_rounded_rect(
                                bx as f32,
                                by as f32,
                                slot_w as f32,
                                badge_h as f32,
                                (3.0 * s).clamp(2.0, 5.0),
                                badge_col.with_alpha(if is_light { 36 } else { 42 }),
                            );
                            text.draw_text(
                                canvas,
                                &entry.ext_badge,
                                bx,
                                by,
                                slot_w,
                                badge_h,
                                TextStyle {
                                    font_family: Some(&mono_font),
                                    monospace: true,
                                    size: (small_sz * 0.76).max(8.5),
                                    bold: true,
                                    color: badge_col,
                                    align: TextAlign::Center,
                                },
                            );
                        }
                    }

                    // Name
                    let nx = bx + slot_w + (8.0 * s).round() as i32;
                    let mut nw = (px + (10.0 * s).round() as i32 + name_w - nx).max(40);
                    let git_mark = pane.git.and_then(|g| g.mark(&entry.name));
                    if let Some(m) = git_mark.filter(|m| *m != crate::git::Mark::Ignored) {
                        let gw = (16.0 * s).round() as i32;
                        let gx = nx + nw - gw;
                        let gh = badge_h.min(gw);
                        let col = git_color(m, accent, warn_col, ok_col, err_col, info_col);
                        canvas.fill_rounded_rect(
                            gx as f32,
                            (ry + (row_h - gh) / 2) as f32,
                            gw as f32,
                            gh as f32,
                            (3.0 * s).clamp(2.0, 5.0),
                            col.with_alpha(if is_light { 40 } else { 48 }),
                        );
                        text.draw_text(
                            canvas,
                            m.letter(),
                            gx,
                            ry + (row_h - gh) / 2,
                            gw,
                            gh,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (small_sz * 0.8).max(8.5),
                                bold: true,
                                color: col,
                                align: TextAlign::Center,
                            },
                        );
                        nw = (nw - gw - (6.0 * s).round() as i32).max(40);
                    }
                    let display_name = if entry.is_symlink {
                        format!("{} ↗", entry.name)
                    } else {
                        entry.name.clone()
                    };
                    let name_col = if git_mark == Some(crate::git::Mark::Ignored) {
                        text_mut
                    } else if entry.is_hidden {
                        text_sec
                    } else {
                        text_pri
                    };
                    let name_style = TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: ui_sz * 0.94,
                        bold: entry.is_dir || is_sel,
                        color: name_col,
                        align: TextAlign::Left,
                    };
                    let mut name_box = nw;
                    if let Some(note) = entry.note.as_deref() {
                        let note_style = TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: small_sz * 0.92,
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Left,
                        };
                        let want = text.measure_width(&display_name, name_style).ceil() as i32;
                        name_box = want.min(nw * 3 / 5);
                        let gap = (10.0 * s).round() as i32;
                        if nw - name_box - gap > (30.0 * s) as i32 {
                            text.draw_text_ellipsized(
                                canvas,
                                note,
                                nx + name_box + gap,
                                ry,
                                nw - name_box - gap,
                                row_h,
                                note_style,
                            );
                        }
                    }
                    text.draw_text_ellipsized(
                        canvas,
                        &display_name,
                        nx,
                        ry,
                        name_box,
                        row_h,
                        name_style,
                    );

                    // Size
                    let sz_txt = if entry.is_dir {
                        "—".to_string()
                    } else {
                        format_size(entry.size)
                    };
                    text.draw_text(
                        canvas,
                        &sz_txt,
                        px + (10.0 * s).round() as i32 + name_w,
                        ry,
                        size_w - (6.0 * s).round() as i32,
                        row_h,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (mono_sz * 0.92).max(9.5),
                            bold: false,
                            color: text_sec,
                            align: TextAlign::Right,
                        },
                    );

                    // Kind
                    if kind_w > 0 {
                        let kind_lbl = entry.kind.label();
                        text.draw_text(
                            canvas,
                            &kind_lbl,
                            px + (10.0 * s).round() as i32 + name_w + size_w,
                            ry,
                            kind_w,
                            row_h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: (small_sz * 0.90).max(9.0),
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Center,
                            },
                        );
                    }

                    // Modified timestamp
                    if mod_w > 0 {
                        text.draw_text(
                            canvas,
                            &entry.modified_str,
                            px + (10.0 * s).round() as i32 + name_w + size_w + kind_w,
                            ry,
                            mod_w - (6.0 * s).round() as i32,
                            row_h,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (mono_sz * 0.88).max(9.0),
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Right,
                            },
                        );
                    }

                    self.hit_zones.push((row_r, hit));
                }

                // Enqueue prefetch rows
                if thumbnails_enabled {
                    for e_idx in (pane.scroll + vis_rows)..end_prefetch {
                        if let Some(entry) = pane.entries.get(e_idx) {
                            if !entry.is_dir && can_thumbnail(&entry.name) {
                                let key = ThumbKey {
                                    path: entry.path.clone(),
                                    size: entry.size,
                                    modified_secs: entry.modified_secs,
                                };
                                if thumbs.get(&key).is_none() {
                                    self.visible_thumb_requests.push((key, is_remote));
                                }
                            }
                        }
                    }
                }

                // Interactive Scrollbar
                if pane.entries.len() > vis_rows {
                    let sw = (5.0 * s).round().max(4.0);
                    let sx = (px + pw) as f32 - sw - 3.0 * s;
                    if let Some(sb) = ScrollbarMetrics::compute(
                        sx,
                        list_y as f32 + 2.0 * s,
                        sw,
                        (list_h as f32 - 4.0 * s).max(16.0),
                        pane.entries.len(),
                        vis_rows,
                        pane.scroll,
                        24.0 * s,
                    ) {
                        sb.render(
                            canvas,
                            self.hovered_scrollbar == Some(p_idx),
                            dragging_scrollbar == Some(p_idx),
                            theme,
                        );
                        self.scrollbars[p_idx] = Some(sb);
                    }
                }
            } else {
                // -------------------------------------------------------------
                // ICON GRID VIEW (WITH LARGE ASYNC THUMBNAILS + VECTOR ICONS)
                // -------------------------------------------------------------
                let sc = icon_scale.clamp(0.65, 1.85);
                let pad_x = (12.0 * s).round() as i32;
                let pad_y = (10.0 * s).round() as i32;
                let gap_x = (8.0 * s).round() as i32;
                let gap_y = (10.0 * s).round() as i32;
                let tile_w = (106.0 * sc * s).round() as i32;
                let tile_h = (112.0 * sc * s).round() as i32;

                let inner_w = (pw - pad_x * 2 - sb_w).max(tile_w);
                let cols = ((inner_w + gap_x) / (tile_w + gap_x).max(1)).max(1) as usize;
                let vis_rows = ((list_h - pad_y + gap_y) / (tile_h + gap_y).max(1)).max(1) as usize;
                self.grid_cols_per_pane[p_idx] = cols;
                self.visible_rows_per_pane[p_idx] = vis_rows;
                self.row_px_per_pane[p_idx] = (tile_h + gap_y) as f32;

                // Distribute remaining horizontal slack gently across tiles or center grid cleanly
                let grid_total_w = (cols as i32) * tile_w + ((cols as i32) - 1).max(0) * gap_x;
                let grid_x0 = px + pad_x + ((inner_w - grid_total_w).max(0) / 2);

                let total_rows = pane.entries.len().div_ceil(cols);
                let scroll_row = pane.scroll.min(total_rows.saturating_sub(vis_rows));
                let r_tile = (7.0 * s).clamp(5.0, 12.0);
                let lbl_sz = (small_sz * (0.86 + 0.08 * sc)).clamp(9.0, 26.0);
                let lbl_line_h = (lbl_sz * 1.28).round() as i32;

                for vis_r in 0..vis_rows {
                    let grid_r = scroll_row + vis_r;
                    if grid_r >= total_rows {
                        break;
                    }
                    let ty_tile = list_y + pad_y + (vis_r as i32) * (tile_h + gap_y);
                    if ty_tile + (tile_h / 2) > status_y {
                        break;
                    }

                    for c in 0..cols {
                        let e_idx = grid_r * cols + c;
                        let Some(entry) = pane.entries.get(e_idx) else {
                            break;
                        };
                        let tx_tile = grid_x0 + (c as i32) * (tile_w + gap_x);
                        let tile_r = Rect {
                            x: tx_tile,
                            y: ty_tile,
                            w: tile_w,
                            h: tile_h,
                        };
                        let hit = UiHit::PaneRow(p_idx, e_idx);
                        let is_sel = pane.selected_set.contains(&e_idx);
                        let is_hov = self.hovered.as_ref() == Some(&hit);
                        let is_drop_dir = drag_visual.is_some() && is_hov && entry.is_dir;

                        if is_drop_dir {
                            canvas.fill_rounded_rect(
                                tile_r.x as f32,
                                tile_r.y as f32,
                                tile_r.w as f32,
                                tile_r.h as f32,
                                r_tile,
                                accent.with_alpha(64),
                            );
                            canvas.stroke_rounded_rect(
                                tile_r.x as f32,
                                tile_r.y as f32,
                                tile_r.w as f32,
                                tile_r.h as f32,
                                r_tile,
                                (1.5 * s).max(1.5),
                                accent,
                            );
                        } else if is_sel {
                            canvas.fill_rounded_rect(
                                tile_r.x as f32,
                                tile_r.y as f32,
                                tile_r.w as f32,
                                tile_r.h as f32,
                                r_tile,
                                if is_active_pane { sel_bg } else { hover_bg },
                            );
                            canvas.stroke_rounded_rect(
                                tile_r.x as f32,
                                tile_r.y as f32,
                                tile_r.w as f32,
                                tile_r.h as f32,
                                r_tile,
                                line_t as f32,
                                if is_active_pane {
                                    accent.with_alpha(180)
                                } else {
                                    border
                                },
                            );
                        } else if is_hov {
                            canvas.fill_rounded_rect(
                                tile_r.x as f32,
                                tile_r.y as f32,
                                tile_r.w as f32,
                                tile_r.h as f32,
                                r_tile,
                                hover_bg,
                            );
                        }
                        if is_active_pane && e_idx == pane.selected && !is_sel && !is_drop_dir {
                            // Keyboard focus on an entry that is not selected.
                            canvas.stroke_rounded_rect(
                                tile_r.x as f32,
                                tile_r.y as f32,
                                tile_r.w as f32,
                                tile_r.h as f32,
                                r_tile,
                                line_t as f32,
                                accent.with_alpha(120),
                            );
                        }

                        // Preview box (top ~60% of tile)
                        let prev_pad_x = (10.0 * s).round() as i32;
                        let prev_pad_top = (8.0 * s).round() as i32;
                        let prev_w = (tile_w - prev_pad_x * 2).max(24);
                        let prev_h = (tile_h - lbl_line_h * 2 - (20.0 * s).round() as i32).max(28);
                        let prev_x = tx_tile + prev_pad_x;
                        let prev_y = ty_tile + prev_pad_top;

                        let badge_col = kind_color(
                            entry.kind, accent, folder_col, ok_col, err_col, info_col, text_sec,
                            is_light,
                        );

                        let mut drew_thumb = false;
                        if thumbnails_enabled && !entry.is_dir && can_thumbnail(&entry.name) {
                            let key = ThumbKey {
                                path: entry.path.clone(),
                                size: entry.size,
                                modified_secs: entry.modified_secs,
                            };
                            if let Some(t) = thumbs.get(&key) {
                                draw_thumb_in_box(
                                    canvas,
                                    &t.large,
                                    prev_x,
                                    prev_y,
                                    prev_w,
                                    prev_h,
                                    (5.0 * s).clamp(3.0, 9.0),
                                    border,
                                    line_t as f32,
                                );
                                drew_thumb = true;
                            } else {
                                self.visible_thumb_requests.push((key, is_remote));
                            }
                        }

                        if !drew_thumb {
                            if entry.is_dir {
                                let fw = (prev_w as f32 * 0.72).round() as i32;
                                let fh =
                                    (fw as f32 * 0.76).round().min(prev_h as f32 * 0.86) as i32;
                                let fx = prev_x + (prev_w - fw) / 2;
                                let fy = prev_y + (prev_h - fh) / 2;
                                draw_folder_icon(canvas, fx, fy, fw, fh, folder_col, s);
                            } else {
                                let doc_h = (prev_h as f32 * 0.88).round() as i32;
                                let doc_w = ((doc_h as f32 * 0.78).round() as i32).min(prev_w);
                                let dx = prev_x + (prev_w - doc_w) / 2;
                                let dy = prev_y + (prev_h - doc_h) / 2;
                                draw_file_card_icon(
                                    canvas,
                                    text,
                                    dx,
                                    dy,
                                    doc_w,
                                    doc_h,
                                    &entry.ext_badge,
                                    badge_col,
                                    surface,
                                    border,
                                    is_light,
                                    &mono_font,
                                    (small_sz * 0.82 * sc).clamp(9.0, 26.0),
                                    s,
                                );
                            }
                        }

                        // Symlink arrow badge
                        if entry.is_symlink {
                            let sym_s = (16.0 * s).round() as i32;
                            let sx = prev_x + prev_w - sym_s;
                            let sy_b = prev_y;
                            canvas.fill_rounded_rect(
                                sx as f32,
                                sy_b as f32,
                                sym_s as f32,
                                sym_s as f32,
                                (3.0 * s).clamp(2.0, 5.0),
                                bar_bg.with_alpha(220),
                            );
                            text.draw_text(
                                canvas,
                                "↗",
                                sx,
                                sy_b,
                                sym_s,
                                sym_s,
                                TextStyle {
                                    font_family: Some(&ui_font),
                                    monospace: false,
                                    size: (small_sz * 0.82).max(8.5),
                                    bold: true,
                                    color: accent,
                                    align: TextAlign::Center,
                                },
                            );
                        }

                        let tile_mark = pane.git.and_then(|g| g.mark(&entry.name));
                        if let Some(m) = tile_mark.filter(|m| *m != crate::git::Mark::Ignored) {
                            let d = (16.0 * s).round() as i32;
                            let gx = tile_r.x + tile_r.w - d - (4.0 * s).round() as i32;
                            let gy = tile_r.y + (4.0 * s).round() as i32;
                            let col = git_color(m, accent, warn_col, ok_col, err_col, info_col);
                            canvas.fill_rounded_rect(
                                gx as f32,
                                gy as f32,
                                d as f32,
                                d as f32,
                                d as f32 / 2.0,
                                col,
                            );
                            text.draw_text(
                                canvas,
                                m.letter(),
                                gx,
                                gy,
                                d,
                                d,
                                TextStyle {
                                    font_family: Some(&mono_font),
                                    monospace: true,
                                    size: (lbl_sz * 0.8).max(8.5),
                                    bold: true,
                                    color: if is_light {
                                        Color::rgba(255, 255, 255, 255)
                                    } else {
                                        Color::rgba(24, 24, 37, 255)
                                    },
                                    align: TextAlign::Center,
                                },
                            );
                        }

                        // 2-line centered filename
                        let text_x = tx_tile + (5.0 * s).round() as i32;
                        let text_w = (tile_w - (10.0 * s).round() as i32).max(20);
                        let text_y = prev_y + prev_h + (5.0 * s).round() as i32;
                        let lbl_style = TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: lbl_sz,
                            bold: entry.is_dir || is_sel,
                            color: if tile_mark == Some(crate::git::Mark::Ignored) {
                                text_mut
                            } else if entry.is_hidden {
                                text_sec
                            } else {
                                text_pri
                            },
                            align: TextAlign::Center,
                        };
                        let (line1, line2) =
                            wrap_filename_two_lines(&entry.name, text_w as f32, text, lbl_style);
                        text.draw_text(
                            canvas, &line1, text_x, text_y, text_w, lbl_line_h, lbl_style,
                        );
                        if let Some(l2) = line2 {
                            text.draw_text(
                                canvas,
                                &l2,
                                text_x,
                                text_y + lbl_line_h,
                                text_w,
                                lbl_line_h,
                                lbl_style,
                            );
                        }

                        self.hit_zones.push((tile_r, hit));
                    }
                }

                // Prefetch 1 extra grid row ahead
                if thumbnails_enabled {
                    let pref_start = (scroll_row + vis_rows) * cols;
                    let pref_end = ((scroll_row + vis_rows + 1) * cols).min(pane.entries.len());
                    for e_idx in pref_start..pref_end {
                        if let Some(entry) = pane.entries.get(e_idx) {
                            if !entry.is_dir && can_thumbnail(&entry.name) {
                                let key = ThumbKey {
                                    path: entry.path.clone(),
                                    size: entry.size,
                                    modified_secs: entry.modified_secs,
                                };
                                if thumbs.get(&key).is_none() {
                                    self.visible_thumb_requests.push((key, is_remote));
                                }
                            }
                        }
                    }
                }

                if total_rows > vis_rows {
                    let sw = (5.0 * s).round().max(4.0);
                    let sx = (px + pw) as f32 - sw - 3.0 * s;
                    if let Some(sb) = ScrollbarMetrics::compute(
                        sx,
                        list_y as f32 + 2.0 * s,
                        sw,
                        (list_h as f32 - 4.0 * s).max(16.0),
                        total_rows,
                        vis_rows,
                        scroll_row,
                        24.0 * s,
                    ) {
                        sb.render(
                            canvas,
                            self.hovered_scrollbar == Some(p_idx),
                            dragging_scrollbar == Some(p_idx),
                            theme,
                        );
                        self.scrollbars[p_idx] = Some(sb);
                    }
                }
            }

            self.hit_zones.push((pane_rect, UiHit::PaneArea(p_idx)));
        }

        // =====================================================================
        // 7. FLOATING CONTEXT MENU OVERLAY (2x HiDPI)
        // =====================================================================
        if let Some(menu) = context_menu {
            if !menu.entries.is_empty() {
                let pad_y = (6.0 * s).round() as i32;
                let pad_x = (5.0 * s).round() as i32;
                let item_h = (28.0 * s).round() as i32;
                let sep_h = (9.0 * s).round() as i32;
                // Wide enough for the longest label (+ shortcut column), so
                // translated entries are not cut off.
                let text_pad = (10.0 * s).round() as i32;
                let label_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: (ui_sz * 0.90).max(10.5),
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                };
                // As wide as the longest shortcut, plus a gap.
                let shortcut_style = TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (mono_sz * 0.84).max(9.0),
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Right,
                };
                let shortcut_w = menu
                    .entries
                    .iter()
                    .filter_map(|e| match e {
                        ContextMenuEntry::Item { shortcut, .. } if !shortcut.is_empty() => {
                            let combo = vexel_i18n::key_combo(shortcut);
                            Some(text.measure_width(&combo, shortcut_style).ceil() as i32)
                        }
                        _ => None,
                    })
                    .max()
                    .unwrap_or(0)
                    + (16.0 * s).round() as i32;
                let needed_w = menu
                    .entries
                    .iter()
                    .filter_map(|e| match e {
                        ContextMenuEntry::Item {
                            label, shortcut, ..
                        } => {
                            let sc_w = if shortcut.is_empty() { 0 } else { shortcut_w };
                            Some(text.measure_width(label, label_style).ceil() as i32 + sc_w)
                        }
                        ContextMenuEntry::Separator => None,
                    })
                    .max()
                    .unwrap_or(0)
                    + text_pad * 2
                    + pad_x * 2
                    + (4.0 * s).round() as i32;
                let menu_w = ((256.0 * s).round() as i32)
                    .max(needed_w)
                    .min(w - (16.0 * s).round() as i32)
                    .max(160);

                let content_h: i32 = menu
                    .entries
                    .iter()
                    .map(|e| match e {
                        ContextMenuEntry::Item { .. } => item_h,
                        ContextMenuEntry::Separator => sep_h,
                    })
                    .sum();
                let menu_h = (content_h + pad_y * 2).min(h - (16.0 * s).round() as i32);

                let margin = (8.0 * s).round() as i32;
                let mut mx = (menu.anchor_x * buf_scale as f64).round() as i32;
                let mut my = (menu.anchor_y * buf_scale as f64).round() as i32;
                if mx + menu_w > w - margin {
                    mx = (mx - menu_w).max(margin);
                }
                if my + menu_h > h - margin {
                    my = (my - menu_h).max(margin);
                }
                mx = mx.clamp(margin, (w - menu_w - margin).max(margin));
                my = my.clamp(margin, (h - menu_h - margin).max(margin));

                let menu_r = Rect {
                    x: mx,
                    y: my,
                    w: menu_w,
                    h: menu_h,
                };
                self.ctx_rect = Some(menu_r);

                let r_menu = (8.0 * s).clamp(6.0, 14.0);
                canvas.fill_rounded_rect(
                    mx as f32 - 2.0 * s,
                    my as f32 + 4.0 * s,
                    menu_w as f32 + 4.0 * s,
                    menu_h as f32 + 4.0 * s,
                    r_menu + 2.0 * s,
                    Color::rgba(0, 0, 0, if is_light { 26 } else { 70 }),
                );
                canvas.fill_rounded_rect(
                    mx as f32,
                    my as f32 + 2.0 * s,
                    menu_w as f32,
                    menu_h as f32 + 2.0 * s,
                    r_menu,
                    Color::rgba(0, 0, 0, if is_light { 36 } else { 95 }),
                );

                let menu_bg = if is_light {
                    Color::rgba(252, 253, 255, 250)
                } else {
                    Color::rgba(
                        surface.r.saturating_add(7),
                        surface.g.saturating_add(8),
                        surface.b.saturating_add(11),
                        248,
                    )
                };
                canvas.fill_rounded_rect(
                    mx as f32,
                    my as f32,
                    menu_w as f32,
                    menu_h as f32,
                    r_menu,
                    menu_bg,
                );
                canvas.stroke_rounded_rect(
                    mx as f32,
                    my as f32,
                    menu_w as f32,
                    menu_h as f32,
                    r_menu,
                    line_t as f32,
                    if is_light {
                        border
                    } else {
                        Color::rgba(
                            border.r.saturating_add(24),
                            border.g.saturating_add(28),
                            border.b.saturating_add(36),
                            235,
                        )
                    },
                );

                let mut cy = my + pad_y;
                for (idx, entry) in menu.entries.iter().enumerate() {
                    match entry {
                        ContextMenuEntry::Separator => {
                            let sy = cy + sep_h / 2;
                            canvas.fill_rect_fast(
                                mx + (10.0 * s).round() as i32,
                                sy,
                                menu_w - (20.0 * s).round() as i32,
                                line_t,
                                border.with_alpha(175),
                            );
                            cy += sep_h;
                        }
                        ContextMenuEntry::Item {
                            action,
                            label,
                            shortcut,
                            enabled,
                            danger,
                        } => {
                            let item_r = Rect {
                                x: mx + pad_x,
                                y: cy,
                                w: menu_w - pad_x * 2,
                                h: item_h,
                            };
                            let hit = UiHit::ContextItem(*action);
                            let is_active = *enabled
                                && (self.hovered == Some(hit.clone())
                                    || menu.selected == Some(idx));

                            if is_active {
                                let hl = if *danger {
                                    err_col.with_alpha(if is_light { 34 } else { 48 })
                                } else {
                                    sel_bg
                                };
                                canvas.fill_rounded_rect(
                                    item_r.x as f32,
                                    item_r.y as f32,
                                    item_r.w as f32,
                                    item_r.h as f32,
                                    r_sm,
                                    hl,
                                );
                            }

                            let lbl_col = if !*enabled {
                                text_mut.with_alpha(150)
                            } else if *danger {
                                err_col
                            } else {
                                text_pri
                            };

                            let sc_w = if shortcut.is_empty() { 0 } else { shortcut_w };
                            text.draw_text(
                                canvas,
                                label,
                                item_r.x + text_pad,
                                item_r.y,
                                (item_r.w - text_pad * 2 - sc_w).max(60),
                                item_r.h,
                                TextStyle {
                                    font_family: Some(&ui_font),
                                    monospace: false,
                                    size: (ui_sz * 0.90).max(10.5),
                                    bold: is_active,
                                    color: lbl_col,
                                    align: TextAlign::Left,
                                },
                            );

                            if !shortcut.is_empty() {
                                text.draw_text(
                                    canvas,
                                    &vexel_i18n::key_combo(shortcut),
                                    item_r.x + item_r.w - text_pad - sc_w,
                                    item_r.y,
                                    sc_w,
                                    item_r.h,
                                    TextStyle {
                                        color: if *enabled {
                                            text_mut
                                        } else {
                                            text_mut.with_alpha(115)
                                        },
                                        ..shortcut_style
                                    },
                                );
                            }

                            if *enabled {
                                self.ctx_hit_zones.push((item_r, hit));
                            }
                            cy += item_h;
                        }
                    }
                }
            }
        }

        // =====================================================================
        // 8. FLOATING NETWORK CONNECT MODAL (SMB / NFS)
        // =====================================================================
        if let Some(dlg) = net_dialog {
            // Subtle backdrop scrim
            canvas.fill_rect_fast(
                0,
                0,
                w,
                h,
                Color::rgba(0, 0, 0, if is_light { 70 } else { 135 }),
            );

            let is_smb = dlg.protocol == NetworkProtocol::Smb;
            let has_shares = !dlg.discovered_shares.is_empty();
            let modal_w = ((440.0 * s).round() as i32)
                .min(w - (24.0 * s).round() as i32)
                .max(280);
            let base_h = if is_smb { 342.0 } else { 250.0 } + if has_shares { 34.0 } else { 0.0 };
            let modal_h = ((base_h * s).round() as i32).min(h - (24.0 * s).round() as i32);
            let mx = (w - modal_w) / 2;
            let my = (h - modal_h) / 2;
            let modal_r = Rect {
                x: mx,
                y: my,
                w: modal_w,
                h: modal_h,
            };
            self.modal_rect = Some(modal_r);

            let r_mod = (10.0 * s).clamp(7.0, 16.0);
            canvas.fill_rounded_rect(
                mx as f32 - 3.0 * s,
                my as f32 + 6.0 * s,
                modal_w as f32 + 6.0 * s,
                modal_h as f32 + 6.0 * s,
                r_mod + 2.0 * s,
                Color::rgba(0, 0, 0, if is_light { 42 } else { 110 }),
            );
            canvas.fill_rounded_rect(
                mx as f32,
                my as f32,
                modal_w as f32,
                modal_h as f32,
                r_mod,
                surface,
            );
            canvas.stroke_rounded_rect(
                mx as f32,
                my as f32,
                modal_w as f32,
                modal_h as f32,
                r_mod,
                line_t as f32,
                border,
            );

            let pad = (16.0 * s).round() as i32;
            let inner_w = modal_w - pad * 2;
            let mut cy = my + (14.0 * s).round() as i32;

            // Header title
            let modal_title = vexel_i18n::t("files.net_modal_title");
            text.draw_text(
                canvas,
                &modal_title,
                mx + pad,
                cy,
                inner_w,
                (24.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz * 1.06,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            cy += (30.0 * s).round() as i32;

            // Protocol tabs: [SMB / CIFS] [NFS]
            let ptab_h = (28.0 * s).round() as i32;
            let ptab_gap = (8.0 * s).round() as i32;
            let ptab_w = (inner_w - ptab_gap) / 2;
            for (i, proto) in [NetworkProtocol::Smb, NetworkProtocol::Nfs]
                .into_iter()
                .enumerate()
            {
                let pr = Rect {
                    x: mx + pad + (i as i32) * (ptab_w + ptab_gap),
                    y: cy,
                    w: ptab_w,
                    h: ptab_h,
                };
                let hit = UiHit::NetDialogProto(proto);
                let active = dlg.protocol == proto;
                canvas.fill_rounded_rect(
                    pr.x as f32,
                    pr.y as f32,
                    pr.w as f32,
                    pr.h as f32,
                    r_sm,
                    if active {
                        accent.with_alpha(52)
                    } else if self.hovered.as_ref() == Some(&hit) {
                        hover_bg
                    } else {
                        bg
                    },
                );
                canvas.stroke_rounded_rect(
                    pr.x as f32,
                    pr.y as f32,
                    pr.w as f32,
                    pr.h as f32,
                    r_sm,
                    line_t as f32,
                    if active { accent } else { border },
                );
                text.draw_text(
                    canvas,
                    proto.label(),
                    pr.x,
                    pr.y,
                    pr.w,
                    pr.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: active,
                        color: if active { accent } else { text_sec },
                        align: TextAlign::Center,
                    },
                );
                self.modal_hit_zones.push((pr, hit));
            }
            cy += ptab_h + (12.0 * s).round() as i32;

            // Input fields
            let field_h = (28.0 * s).round() as i32;
            let lbl_h = (16.0 * s).round() as i32;

            let draw_field = |canvas: &mut Canvas,
                              text: &mut TextEngine,
                              zones: &mut Vec<(Rect, UiHit)>,
                              label: &str,
                              val: &str,
                              placeholder: &str,
                              masked: bool,
                              field: NetField,
                              fx: i32,
                              fy: i32,
                              fw: i32| {
                text.draw_text(
                    canvas,
                    label,
                    fx,
                    fy,
                    fw,
                    lbl_h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 0.90).max(9.0),
                        bold: false,
                        color: text_sec,
                        align: TextAlign::Left,
                    },
                );
                let box_r = Rect {
                    x: fx,
                    y: fy + lbl_h + (2.0 * s).round() as i32,
                    w: fw,
                    h: field_h,
                };
                let focused = dlg.active_field == field;
                canvas.fill_rounded_rect(
                    box_r.x as f32,
                    box_r.y as f32,
                    box_r.w as f32,
                    box_r.h as f32,
                    r_sm,
                    bg,
                );
                canvas.stroke_rounded_rect(
                    box_r.x as f32,
                    box_r.y as f32,
                    box_r.w as f32,
                    box_r.h as f32,
                    r_sm,
                    line_t as f32,
                    if focused { accent } else { border },
                );
                let shown = if val.is_empty() && !focused {
                    placeholder.to_string()
                } else {
                    let display_val = if masked {
                        "•".repeat(val.chars().count())
                    } else {
                        val.to_string()
                    };
                    if focused {
                        format!("{display_val}▏")
                    } else {
                        display_val
                    }
                };
                text.draw_text(
                    canvas,
                    &shown,
                    box_r.x + (8.0 * s).round() as i32,
                    box_r.y,
                    box_r.w - (16.0 * s).round() as i32,
                    box_r.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: mono_sz,
                        bold: false,
                        color: if val.is_empty() && !focused {
                            text_mut
                        } else {
                            text_pri
                        },
                        align: TextAlign::Left,
                    },
                );
                zones.push((box_r, UiHit::NetDialogField(field)));
            };

            // Field 1: Host
            let host_hint = vexel_i18n::t("ux.files_net_host_hint");
            draw_field(
                canvas,
                text,
                &mut self.modal_hit_zones,
                &vexel_i18n::t("files.net_server"),
                &dlg.host,
                &host_hint,
                false,
                NetField::Host,
                mx + pad,
                cy,
                inner_w,
            );
            cy += lbl_h + field_h + (10.0 * s).round() as i32;

            // Field 2: Share / Export + inline "Suchen" probe button
            let probe_w = (76.0 * s).round() as i32;
            let share_w = inner_w - probe_w - (8.0 * s).round() as i32;
            let share_lbl = if is_smb {
                vexel_i18n::t("files.net_share")
            } else {
                vexel_i18n::t("files.net_export")
            };
            let share_ph = if is_smb {
                "z. B. media"
            } else {
                "z. B. /export/media"
            };
            draw_field(
                canvas,
                text,
                &mut self.modal_hit_zones,
                &share_lbl,
                &dlg.share,
                share_ph,
                false,
                NetField::Share,
                mx + pad,
                cy,
                share_w,
            );
            let probe_r = Rect {
                x: mx + pad + share_w + (8.0 * s).round() as i32,
                y: cy + lbl_h + (2.0 * s).round() as i32,
                w: probe_w,
                h: field_h,
            };
            let probe_hit = UiHit::NetDialogProbe;
            let probe_hov = self.hovered.as_ref() == Some(&probe_hit);
            canvas.fill_rounded_rect(
                probe_r.x as f32,
                probe_r.y as f32,
                probe_r.w as f32,
                probe_r.h as f32,
                r_sm,
                if probe_hov { accent.with_alpha(45) } else { bg },
            );
            canvas.stroke_rounded_rect(
                probe_r.x as f32,
                probe_r.y as f32,
                probe_r.w as f32,
                probe_r.h as f32,
                r_sm,
                line_t as f32,
                if probe_hov { accent } else { border },
            );
            let probe_lbl = vexel_i18n::t("files.net_probe");
            text.draw_text(
                canvas,
                &probe_lbl,
                probe_r.x,
                probe_r.y,
                probe_r.w,
                probe_r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: if probe_hov { accent } else { text_pri },
                    align: TextAlign::Center,
                },
            );
            self.modal_hit_zones.push((probe_r, probe_hit));
            cy += lbl_h + field_h + (8.0 * s).round() as i32;

            // Discovered share chips (if any)
            if has_shares {
                let chip_h = (22.0 * s).round() as i32;
                let mut chip_x = mx + pad;
                let max_chip_x = mx + pad + inner_w;
                for sh in dlg.discovered_shares.iter().take(6) {
                    let chip_style = TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_sz * 0.86).max(8.5),
                        bold: false,
                        color: accent,
                        align: TextAlign::Center,
                    };
                    let cw = (text.measure_width(sh, chip_style).ceil() as i32
                        + (14.0 * s).round() as i32)
                        .min(max_chip_x - chip_x);
                    if cw < (28.0 * s) as i32 {
                        break;
                    }
                    let cr = Rect {
                        x: chip_x,
                        y: cy,
                        w: cw,
                        h: chip_h,
                    };
                    let hit = UiHit::NetDialogPickShare(sh.clone());
                    let active = dlg.share == *sh;
                    canvas.fill_rounded_rect(
                        cr.x as f32,
                        cr.y as f32,
                        cr.w as f32,
                        cr.h as f32,
                        r_sm,
                        if active || self.hovered.as_ref() == Some(&hit) {
                            accent.with_alpha(52)
                        } else {
                            bg
                        },
                    );
                    canvas.stroke_rounded_rect(
                        cr.x as f32,
                        cr.y as f32,
                        cr.w as f32,
                        cr.h as f32,
                        r_sm,
                        line_t as f32,
                        if active { accent } else { border },
                    );
                    text.draw_text(canvas, sh, cr.x, cr.y, cr.w, cr.h, chip_style);
                    self.modal_hit_zones.push((cr, hit));
                    chip_x += cw + (6.0 * s).round() as i32;
                }
                cy += chip_h + (8.0 * s).round() as i32;
            }

            // SMB credentials (side-by-side: Benutzer + Passwort)
            if is_smb {
                let half_gap = (10.0 * s).round() as i32;
                let half_w = (inner_w - half_gap) / 2;
                let guest_ph = vexel_i18n::t("ux.files_net_guest");
                draw_field(
                    canvas,
                    text,
                    &mut self.modal_hit_zones,
                    &vexel_i18n::t("files.net_user"),
                    &dlg.username,
                    &guest_ph,
                    false,
                    NetField::Username,
                    mx + pad,
                    cy,
                    half_w,
                );
                draw_field(
                    canvas,
                    text,
                    &mut self.modal_hit_zones,
                    &vexel_i18n::t("files.net_password"),
                    &dlg.password,
                    "••••••",
                    true,
                    NetField::Password,
                    mx + pad + half_w + half_gap,
                    cy,
                    half_w,
                );
                cy += lbl_h + field_h + (10.0 * s).round() as i32;
            }

            // Save bookmark checkbox
            let chk_h = (22.0 * s).round() as i32;
            let chk_r = Rect {
                x: mx + pad,
                y: cy,
                w: (230.0 * s).round() as i32,
                h: chk_h,
            };
            let save_bm = vexel_i18n::t("ux.files_net_save_bookmark");
            let chk_lbl = if dlg.save_bookmark {
                format!("[✓] {save_bm}")
            } else {
                format!("[  ] {save_bm}")
            };
            text.draw_text(
                canvas,
                &chk_lbl,
                chk_r.x,
                chk_r.y,
                chk_r.w,
                chk_r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
            self.modal_hit_zones
                .push((chk_r, UiHit::NetDialogToggleSave));
            cy += chk_h + (6.0 * s).round() as i32;

            // Busy / Error message
            if let Some(ref msg) = dlg.busy_msg {
                text.draw_text(
                    canvas,
                    msg,
                    mx + pad,
                    cy,
                    inner_w,
                    (20.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 0.92).max(9.0),
                        bold: false,
                        color: info_col,
                        align: TextAlign::Left,
                    },
                );
            } else if let Some(ref err) = dlg.error_msg {
                text.draw_text(
                    canvas,
                    err,
                    mx + pad,
                    cy,
                    inner_w,
                    (20.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 0.92).max(9.0),
                        bold: false,
                        color: err_col,
                        align: TextAlign::Left,
                    },
                );
            }

            // Footer buttons: Abbrechen + Verbinden
            let fbtn_h = (30.0 * s).round() as i32;
            let fbtn_w = (104.0 * s).round() as i32;
            let fy = my + modal_h - fbtn_h - (14.0 * s).round() as i32;

            let sub_r = Rect {
                x: mx + modal_w - pad - fbtn_w,
                y: fy,
                w: fbtn_w,
                h: fbtn_h,
            };
            let cancel_r = Rect {
                x: sub_r.x - fbtn_w - (8.0 * s).round() as i32,
                y: fy,
                w: fbtn_w,
                h: fbtn_h,
            };

            canvas.fill_rounded_rect(
                cancel_r.x as f32,
                cancel_r.y as f32,
                cancel_r.w as f32,
                cancel_r.h as f32,
                r_sm,
                if self.hovered == Some(UiHit::NetDialogCancel) {
                    hover_bg
                } else {
                    bg
                },
            );
            canvas.stroke_rounded_rect(
                cancel_r.x as f32,
                cancel_r.y as f32,
                cancel_r.w as f32,
                cancel_r.h as f32,
                r_sm,
                line_t as f32,
                border,
            );
            let cancel_lbl = vexel_i18n::t("common.cancel");
            text.draw_text(
                canvas,
                &cancel_lbl,
                cancel_r.x,
                cancel_r.y,
                cancel_r.w,
                cancel_r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: false,
                    color: text_pri,
                    align: TextAlign::Center,
                },
            );
            self.modal_hit_zones
                .push((cancel_r, UiHit::NetDialogCancel));

            canvas.fill_rounded_rect(
                sub_r.x as f32,
                sub_r.y as f32,
                sub_r.w as f32,
                sub_r.h as f32,
                r_sm,
                accent,
            );
            let conn_lbl = vexel_i18n::t("files.net_connect");
            text.draw_text(
                canvas,
                &conn_lbl,
                sub_r.x,
                sub_r.y,
                sub_r.w,
                sub_r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: accent_txt,
                    align: TextAlign::Center,
                },
            );
            self.modal_hit_zones.push((sub_r, UiHit::NetDialogSubmit));
        }

        // =====================================================================
        // 9. VISUAL DRAG-AND-DROP GHOST PILL
        // =====================================================================
        if let Some(drag) = drag_visual.filter(|d| !d.label.is_empty()) {
            let prefix = if drag.is_copy { "+ " } else { "→ " };
            let ghost_txt = if drag.count > 1 {
                format!("{prefix}{} (+{})", drag.label, drag.count - 1)
            } else {
                format!("{prefix}{}", drag.label)
            };
            let ghost_style = TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: accent_txt,
                align: TextAlign::Left,
            };
            let tw = text.measure_width(&ghost_txt, ghost_style).min(240.0 * s);
            let pill_w = tw + 20.0 * s;
            let pill_h = 26.0 * s;
            let gx = ((drag.x as f32) * buf_scale + 14.0 * s)
                .clamp(6.0 * s, (w as f32 - pill_w - 6.0 * s).max(6.0 * s));
            let gy = ((drag.y as f32) * buf_scale + 14.0 * s)
                .clamp(6.0 * s, (h as f32 - pill_h - 6.0 * s).max(6.0 * s));
            canvas.fill_rounded_rect(
                gx,
                gy + 2.0 * s,
                pill_w,
                pill_h,
                6.0 * s,
                Color::rgba(0, 0, 0, 95),
            );
            canvas.fill_rounded_rect(gx, gy, pill_w, pill_h, 6.0 * s, accent.with_alpha(232));
            text.draw_text_ellipsized(
                canvas,
                &ghost_txt,
                (gx + 10.0 * s).round() as i32,
                gy.round() as i32,
                (pill_w - 20.0 * s).round() as i32,
                pill_h.round() as i32,
                ghost_style,
            );
        }

        // =====================================================================
        // 10. CONFIRMATION MODAL (Permanent Delete)
        // =====================================================================
        if let Some(cm) = confirm_modal {
            let rects = draw_confirm_modal(
                canvas,
                text,
                w as f32,
                h as f32,
                s,
                theme,
                cm.title,
                cm.message,
                cm.confirm_label,
                cm.cancel_label,
                true,
                self.hovered_confirm == Some(true),
                self.hovered_confirm == Some(false),
            );
            cm.focus.draw(canvas, rects.0, rects.1, s, theme);
            self.confirm_rects = Some(rects);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn kind_color(
    kind: EntryKind,
    accent: Color,
    folder_col: Color,
    ok_col: Color,
    err_col: Color,
    info_col: Color,
    text_sec: Color,
    is_light: bool,
) -> Color {
    match kind {
        EntryKind::Dir => folder_col,
        EntryKind::Code => accent,
        EntryKind::Config => info_col,
        EntryKind::Image => ok_col,
        // The theme has no colours left for these two.
        EntryKind::Archive if is_light => Color::rgba(140, 30, 125, 255),
        EntryKind::AudioVideo if is_light => Color::rgba(20, 80, 180, 255),
        EntryKind::Archive => Color::rgba(196, 132, 252, 255),
        EntryKind::Binary => err_col,
        EntryKind::AudioVideo => Color::rgba(76, 209, 224, 255),
        _ => text_sec,
    }
}

/// Blits an aspect-fit thumbnail centered inside `(bx, by, bw, bh)` with rounded corners & border.
#[allow(clippy::too_many_arguments)]
fn draw_thumb_in_box(
    canvas: &mut Canvas,
    thumb: &ThumbBitmap,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
    radius: f32,
    border: Color,
    stroke_w: f32,
) {
    if thumb.width == 0 || thumb.height == 0 || bw <= 0 || bh <= 0 {
        return;
    }
    let scale = (bw as f32 / thumb.width as f32)
        .min(bh as f32 / thumb.height as f32)
        .min(1.0);
    let dw = ((thumb.width as f32 * scale).round() as i32).clamp(4, bw);
    let dh = ((thumb.height as f32 * scale).round() as i32).clamp(4, bh);
    let dx = bx + (bw - dw) / 2;
    let dy = by + (bh - dh) / 2;

    canvas.draw_rgba_rounded(
        &thumb.rgba,
        thumb.width,
        thumb.height,
        dx,
        dy,
        dw,
        dh,
        radius,
    );
    canvas.stroke_rounded_rect(
        dx as f32,
        dy as f32,
        dw as f32,
        dh as f32,
        radius,
        stroke_w,
        border.with_alpha(180),
    );
}

/// Crisp vector folder icon (tab + body + subtle highlight sheen).
fn draw_folder_icon(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, col: Color, s: f32) {
    if w < 8 || h < 6 {
        return;
    }
    let tab_w = (w as f32 * 0.44).round();
    let tab_h = (h as f32 * 0.24).round().max(3.0);
    let r = (3.5 * s).clamp(2.0, (w.min(h) as f32) * 0.18);

    // Darker back folder flap + tab
    let back_col = Color::rgba(
        (col.r as u16 * 82 / 100) as u8,
        (col.g as u16 * 82 / 100) as u8,
        (col.b as u16 * 82 / 100) as u8,
        245,
    );
    canvas.fill_rounded_rect(x as f32, y as f32, tab_w, tab_h + r, r * 0.8, back_col);
    canvas.fill_rounded_rect(
        x as f32,
        y as f32 + tab_h * 0.55,
        w as f32,
        (h as f32 - tab_h * 0.55).max(4.0),
        r,
        back_col,
    );

    // Front folder body
    let body_y = y as f32 + tab_h * 0.92;
    let body_h = (h as f32 - tab_h * 0.92).max(4.0);
    canvas.fill_rounded_rect(x as f32, body_y, w as f32, body_h, r, col);

    // Subtle top highlight line on front flap
    let hl_h = (1.5 * s).clamp(1.0, 3.0);
    canvas.fill_rounded_rect(
        x as f32 + r * 0.5,
        body_y + hl_h * 0.5,
        (w as f32 - r).max(4.0),
        hl_h,
        hl_h * 0.5,
        Color::rgba(255, 255, 255, 64),
    );
}

/// Crisp stylized document card icon with accent header strip & centered extension badge.
#[allow(clippy::too_many_arguments)]
fn draw_file_card_icon(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    badge: &str,
    badge_col: Color,
    surface: Color,
    border: Color,
    is_light: bool,
    mono_font: &str,
    font_sz: f32,
    s: f32,
) {
    let r = (5.0 * s).clamp(3.0, 9.0);
    let card_bg = if is_light {
        Color::rgba(255, 255, 255, 240)
    } else {
        Color::rgba(
            surface.r.saturating_add(10),
            surface.g.saturating_add(12),
            surface.b.saturating_add(16),
            245,
        )
    };
    canvas.fill_rounded_rect(x as f32, y as f32, w as f32, h as f32, r, card_bg);
    canvas.stroke_rounded_rect(
        x as f32,
        y as f32,
        w as f32,
        h as f32,
        r,
        (1.0 * s).max(1.0),
        border,
    );

    // Accent strip along top
    let strip_h = (5.0 * s).clamp(3.0, 8.0);
    canvas.fill_rounded_rect(
        x as f32 + 3.0 * s,
        y as f32 + 3.0 * s,
        (w as f32 - 6.0 * s).max(4.0),
        strip_h,
        strip_h * 0.5,
        badge_col.with_alpha(190),
    );

    // Subtle decorative text lines
    let line_h = (2.0 * s).clamp(1.5, 3.0);
    let ly0 = y as f32 + strip_h + (8.0 * s);
    if ly0 + line_h * 3.0 < (y + h) as f32 - (18.0 * s) {
        canvas.fill_rounded_rect(
            x as f32 + 6.0 * s,
            ly0,
            (w as f32 * 0.58).max(4.0),
            line_h,
            1.0,
            border.with_alpha(140),
        );
        canvas.fill_rounded_rect(
            x as f32 + 6.0 * s,
            ly0 + line_h + 3.0 * s,
            (w as f32 * 0.42).max(4.0),
            line_h,
            1.0,
            border.with_alpha(100),
        );
    }

    // Extension pill at bottom half of card
    let pill_h = (18.0 * s).round().min(h as f32 * 0.45) as i32;
    let pill_w = (w - (8.0 * s).round() as i32).max(16);
    let px = x + (w - pill_w) / 2;
    let py = y + h - pill_h - (6.0 * s).round() as i32;
    canvas.fill_rounded_rect(
        px as f32,
        py as f32,
        pill_w as f32,
        pill_h as f32,
        (3.0 * s).clamp(2.0, 6.0),
        badge_col.with_alpha(if is_light { 38 } else { 48 }),
    );
    text.draw_text(
        canvas,
        badge,
        px,
        py,
        pill_w,
        pill_h,
        TextStyle {
            font_family: Some(mono_font),
            monospace: true,
            size: font_sz,
            bold: true,
            color: badge_col,
            align: TextAlign::Center,
        },
    );
}

/// Wraps a filename onto at most 2 centered lines for Icon Grid tiles, ellipsizing line 2 if needed.
fn wrap_filename_two_lines(
    name: &str,
    max_w: f32,
    text: &mut TextEngine,
    style: TextStyle<'_>,
) -> (String, Option<String>) {
    if text.measure_width(name, style) <= max_w {
        return (name.to_string(), None);
    }

    let chars: Vec<(usize, char)> = name.char_indices().collect();
    if chars.is_empty() {
        return (String::new(), None);
    }

    // Find split index for line 1
    let mut split_char_idx = 1usize;
    for i in 1..=chars.len() {
        let byte_end = if i < chars.len() {
            chars[i].0
        } else {
            name.len()
        };
        if text.measure_width(&name[..byte_end], style) > max_w {
            split_char_idx = (i - 1).max(1);
            break;
        }
        split_char_idx = i;
    }

    if split_char_idx >= chars.len() {
        return (name.to_string(), None);
    }

    // Prefer splitting cleanly after space / '-' / '_' / '.' near end of line 1
    let search_start = split_char_idx.saturating_sub(6).max(1);
    let mut nice_split = split_char_idx;
    for i in (search_start..split_char_idx).rev() {
        let ch = chars[i].1;
        if ch == ' ' || ch == '-' || ch == '_' || ch == '.' {
            nice_split = i + 1;
            break;
        }
    }

    let split_byte = chars[nice_split].0;
    let line1 = name[..split_byte].trim_end().to_string();
    let rest = name[split_byte..].trim_start();

    if rest.is_empty() {
        return (line1, None);
    }

    if text.measure_width(rest, style) <= max_w {
        return (line1, Some(rest.to_string()));
    }

    // Ellipsize line 2 cleanly
    let rest_chars: Vec<(usize, char)> = rest.char_indices().collect();
    let mut fit_byte = 0usize;
    for i in 1..=rest_chars.len() {
        let byte_end = if i < rest_chars.len() {
            rest_chars[i].0
        } else {
            rest.len()
        };
        let cand = format!("{}…", &rest[..byte_end]);
        if text.measure_width(&cand, style) > max_w {
            break;
        }
        fit_byte = byte_end;
    }
    let line2 = if fit_byte == 0 {
        "…".to_string()
    } else {
        format!("{}…", &rest[..fit_byte])
    };
    (line1, Some(line2))
}

fn git_color(
    m: crate::git::Mark,
    accent: Color,
    warn: Color,
    ok: Color,
    err: Color,
    info: Color,
) -> Color {
    use crate::git::Mark;
    match m {
        Mark::Modified => warn,
        Mark::Added => ok,
        Mark::Untracked => info,
        Mark::Renamed => accent,
        Mark::Deleted | Mark::Conflict => err,
        Mark::Ignored => info,
    }
}

/// Draws crisp minimalist vector sidebar icons (matching `vexel-settings`), returning `true`
/// when handled or `false` to fall back to the 2-letter text pill for unknown badges.
fn draw_sidebar_place_icon(
    canvas: &mut Canvas,
    badge: &str,
    x: f32,
    y: f32,
    size: f32,
    col: Color,
    s: f32,
) -> bool {
    let cx = x + size * 0.5;
    let cy = y + size * 0.5;
    let r = (size * 0.36).max(4.5);
    let sw = (1.35 * s).max(1.1);
    match badge {
        // Home: house silhouette
        "HM" => {
            canvas.draw_polyline_aa(
                &[
                    (cx - r, cy - r * 0.05),
                    (cx, cy - r * 0.95),
                    (cx + r, cy - r * 0.05),
                ],
                sw,
                col,
            );
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.68, cy - r * 0.05),
                    (cx - r * 0.68, cy + r * 0.85),
                    (cx + r * 0.68, cy + r * 0.85),
                    (cx + r * 0.68, cy - r * 0.05),
                ],
                sw,
                col,
            );
            true
        }
        // Recent: clock face
        "RC" => {
            let mut pts = Vec::with_capacity(17);
            for i in 0..=16 {
                let a = (i as f32 / 16.0) * std::f32::consts::TAU;
                pts.push((cx + r * 0.88 * a.cos(), cy + r * 0.88 * a.sin()));
            }
            canvas.draw_polyline_aa(&pts, sw, col);
            canvas.draw_polyline_aa(
                &[(cx, cy - r * 0.52), (cx, cy), (cx + r * 0.42, cy + r * 0.2)],
                sw,
                col,
            );
            true
        }
        // Desktop: monitor frame + stand
        "DK" => {
            canvas.stroke_rounded_rect(
                cx - r,
                cy - r * 0.82,
                r * 2.0,
                r * 1.28,
                (2.0 * s).max(1.5),
                sw,
                col,
            );
            canvas.draw_line_aa(cx, cy + r * 0.46, cx, cy + r * 0.85, sw, col);
            canvas.draw_line_aa(
                cx - r * 0.48,
                cy + r * 0.85,
                cx + r * 0.48,
                cy + r * 0.85,
                sw,
                col,
            );
            true
        }
        // Documents: page outline + text lines
        "DO" => {
            canvas.stroke_rounded_rect(
                cx - r * 0.72,
                cy - r * 0.9,
                r * 1.44,
                r * 1.8,
                (1.8 * s).max(1.2),
                sw,
                col,
            );
            canvas.draw_line_aa(
                cx - r * 0.36,
                cy - r * 0.3,
                cx + r * 0.36,
                cy - r * 0.3,
                sw,
                col,
            );
            canvas.draw_line_aa(
                cx - r * 0.36,
                cy + r * 0.1,
                cx + r * 0.36,
                cy + r * 0.1,
                sw,
                col,
            );
            canvas.draw_line_aa(
                cx - r * 0.36,
                cy + r * 0.5,
                cx + r * 0.16,
                cy + r * 0.5,
                sw,
                col,
            );
            true
        }
        // Downloads: down arrow + tray
        "DL" => {
            canvas.draw_line_aa(cx, cy - r * 0.85, cx, cy + r * 0.35, sw, col);
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.48, cy - r * 0.05),
                    (cx, cy + r * 0.42),
                    (cx + r * 0.48, cy - r * 0.05),
                ],
                sw,
                col,
            );
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.85, cy + r * 0.45),
                    (cx - r * 0.85, cy + r * 0.82),
                    (cx + r * 0.85, cy + r * 0.82),
                    (cx + r * 0.85, cy + r * 0.45),
                ],
                sw,
                col,
            );
            true
        }
        // Pictures: photo frame + mountain peak
        "IM" => {
            canvas.stroke_rounded_rect(
                cx - r * 0.92,
                cy - r * 0.76,
                r * 1.84,
                r * 1.52,
                (2.0 * s).max(1.5),
                sw,
                col,
            );
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.72, cy + r * 0.55),
                    (cx - r * 0.18, cy - r * 0.08),
                    (cx + r * 0.18, cy + r * 0.28),
                    (cx + r * 0.46, cy + r * 0.02),
                    (cx + r * 0.75, cy + r * 0.55),
                ],
                sw,
                col,
            );
            true
        }
        // Code: `< >` brackets
        "CD" => {
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.25, cy - r * 0.62),
                    (cx - r * 0.88, cy),
                    (cx - r * 0.25, cy + r * 0.62),
                ],
                sw,
                col,
            );
            canvas.draw_polyline_aa(
                &[
                    (cx + r * 0.25, cy - r * 0.62),
                    (cx + r * 0.88, cy),
                    (cx + r * 0.25, cy + r * 0.62),
                ],
                sw,
                col,
            );
            true
        }
        // Filesystem root / Drives: disk enclosure + LED dot
        "/" | "HD" | "USB" | "DSK" => {
            canvas.stroke_rounded_rect(
                cx - r * 0.92,
                cy - r * 0.52,
                r * 1.84,
                r * 1.04,
                (2.2 * s).max(1.5),
                sw,
                col,
            );
            canvas.fill_rounded_rect(
                cx + r * 0.34,
                cy - r * 0.14,
                r * 0.28,
                r * 0.28,
                r * 0.14,
                col,
            );
            true
        }
        // Trash: bin lid + basket
        "TR" => {
            canvas.draw_line_aa(
                cx - r * 0.82,
                cy - r * 0.52,
                cx + r * 0.82,
                cy - r * 0.52,
                sw,
                col,
            );
            canvas.draw_line_aa(
                cx - r * 0.3,
                cy - r * 0.82,
                cx + r * 0.3,
                cy - r * 0.82,
                sw,
                col,
            );
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.62, cy - r * 0.45),
                    (cx - r * 0.5, cy + r * 0.82),
                    (cx + r * 0.5, cy + r * 0.82),
                    (cx + r * 0.62, cy - r * 0.45),
                ],
                sw,
                col,
            );
            canvas.draw_line_aa(
                cx - r * 0.18,
                cy - r * 0.15,
                cx - r * 0.14,
                cy + r * 0.52,
                sw,
                col,
            );
            canvas.draw_line_aa(
                cx + r * 0.18,
                cy - r * 0.15,
                cx + r * 0.14,
                cy + r * 0.52,
                sw,
                col,
            );
            true
        }
        // Bookmarks: ribbon bookmark
        "BM" => {
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.58, cy - r * 0.84),
                    (cx + r * 0.58, cy - r * 0.84),
                    (cx + r * 0.58, cy + r * 0.84),
                    (cx, cy + r * 0.38),
                    (cx - r * 0.58, cy + r * 0.84),
                    (cx - r * 0.58, cy - r * 0.84),
                ],
                sw,
                col,
            );
            true
        }
        // Music / Videos / generic folder
        "MU" | "VD" => {
            canvas.draw_polyline_aa(
                &[
                    (cx - r * 0.88, cy - r * 0.58),
                    (cx - r * 0.25, cy - r * 0.58),
                    (cx - r * 0.05, cy - r * 0.35),
                    (cx + r * 0.88, cy - r * 0.35),
                    (cx + r * 0.88, cy + r * 0.66),
                    (cx - r * 0.88, cy + r * 0.66),
                    (cx - r * 0.88, cy - r * 0.58),
                ],
                sw,
                col,
            );
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(label: &str, kind: PlaceKind) -> SidebarPlace {
        SidebarPlace {
            kind,
            ..SidebarPlace::new(label.into(), "HM", format!("/{label}").into())
        }
    }

    /// Draws a window of `w` x `h` with these places and files.
    fn draw(
        r: &mut FilesRenderer,
        theme: &Theme,
        (w, h): (u32, u32),
        places: &[SidebarPlace],
        saved: &[NetworkBookmark],
        entries: &[FileEntry],
        menu: Option<&ContextMenuState>,
    ) -> Canvas {
        let mut canvas = Canvas::new(w, h).unwrap();
        let dir = PathBuf::from("/");
        let selected_set = HashSet::from([0]);
        let pane = PaneView {
            dir: &dir,
            entries,
            selected: 0,
            selected_set: &selected_set,
            scroll: 0,
            sort_col: SortColumn::Name,
            sort_asc: true,
            filter: "",
            error: None,
            view_mode: ViewMode::List,
            network_proto: None,
            banner: None,
            git: None,
        };
        r.render(
            &mut canvas,
            &mut TextEngine::new(),
            theme,
            &["/".into()],
            0,
            places,
            &[],
            saved,
            &[pane],
            0,
            false,
            false,
            false,
            1.0,
            &ThumbnailCache::spawn(4, 1),
            false,
            false,
            InputMode::None,
            &mut TextInput::new(),
            "",
            "",
            None,
            menu,
            None,
            None,
            None,
            None,
            None,
            None,
            1.0,
            None,
        );
        // For a look at the result: VEXEL_TEST_PNG=/some/dir cargo test ...
        if let Some(dir) = std::env::var_os("VEXEL_TEST_PNG") {
            let name = std::thread::current().name().unwrap_or("x").to_string();
            let path = PathBuf::from(dir).join(format!("{name}-{}-{w}x{h}.png", theme.meta.id));
            image::save_buffer(path, canvas.as_rgba_bytes(), w, h, image::ColorType::Rgba8)
                .unwrap();
        }
        canvas
    }

    #[test]
    fn type_badges_are_readable_in_every_theme() {
        fn luminance(c: Color) -> f32 {
            let lin = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
        }
        let names = ["a.zip", "a.mp4", "a.rs", "a.toml", "a.png", "a.txt"];
        let entries: Vec<FileEntry> = names
            .iter()
            .map(|n| {
                let (kind, ext_badge) = crate::fs_ops::classify_entry(n, false, false);
                FileEntry {
                    name: n.to_string(),
                    path: format!("/{n}").into(),
                    is_dir: false,
                    is_hidden: false,
                    is_symlink: false,
                    size: 80_000,
                    modified_secs: 0,
                    modified_str: "—".into(),
                    kind,
                    ext_badge,
                    note: None,
                }
            })
            .collect();
        for theme in ["latte", "frappe", "macchiato", "mocha"] {
            let theme = Theme::from_file(format!("../../themes/catppuccin-{theme}.toml")).unwrap();
            let is_light = theme.meta.appearance == Appearance::Light;
            let col = |hex: &str| Color::from_hex(hex).unwrap();
            let c = &theme.colors;
            let bg = col(&c.bg);
            for e in &entries {
                let fg = kind_color(
                    e.kind,
                    col(&c.accent),
                    bg,
                    col(&c.ok),
                    col(&c.err),
                    col(&c.info),
                    col(&c.text_secondary),
                    is_light,
                );
                let mix = |f: u8, b: u8| (f as f32 * 0.15 + b as f32 * 0.85) as u8;
                let box_col = Color::rgba(mix(fg.r, bg.r), mix(fg.g, bg.g), mix(fg.b, bg.b), 255);
                let (a, b) = (luminance(fg) + 0.05, luminance(box_col) + 0.05);
                let contrast = a.max(b) / a.min(b);
                assert!(contrast > 3.5, "{} {}: {contrast}", theme.meta.id, e.name);
            }
            let mut r = FilesRenderer::new();
            draw(&mut r, &theme, (900, 420), &[], &[], &entries, None);
        }
    }

    #[test]
    fn menus_have_room_for_labels_and_shortcuts() {
        let label = "Mehrere Dateien nacheinander umbenennen und sortieren …";
        let menu = ContextMenuState {
            anchor_x: 300.0,
            anchor_y: 100.0,
            selected: None,
            entries: vec![ContextMenuEntry::Item {
                action: ContextAction::RecursiveSearch,
                label: label.into(),
                shortcut: "Ctrl+Shift+F",
                enabled: true,
                danger: false,
            }],
        };
        let theme = Theme::from_file("../../themes/catppuccin-latte.toml").unwrap();
        let mut r = FilesRenderer::new();
        draw(&mut r, &theme, (1000, 420), &[], &[], &[], Some(&menu));
        let mut text = TextEngine::new();
        let s = vexel_ui::ui_layout_scale(1.0);
        let mut width = |t: &str, size: f32, mono: bool| {
            let style = TextStyle {
                font_family: Some(if mono {
                    &theme.typography.mono_font
                } else {
                    &theme.typography.ui_font
                }),
                monospace: mono,
                size,
                bold: false,
                color: Color::WHITE,
                align: TextAlign::Left,
            };
            text.measure_width(t, style)
        };
        let label_w = width(label, theme.typography.base_size * s * 0.94 * 0.9, false);
        let combo = vexel_i18n::key_combo("Ctrl+Shift+F");
        let combo_w = width(&combo, theme.typography.mono_size * s * 0.84 * 0.84, true);
        assert!(r.ctx_rect.unwrap().w as f32 > label_w + combo_w);
    }

    #[test]
    fn a_small_window_reaches_every_place() {
        let mut places: Vec<SidebarPlace> = (0..8)
            .map(|i| place(&format!("p{i}"), PlaceKind::Standard))
            .collect();
        places.extend(
            (0..4).map(|i| place(&format!("mark{i}"), PlaceKind::Bookmark { missing: false })),
        );
        places.push(place(
            "stick",
            PlaceKind::Drive {
                idx: 0,
                mounted: true,
                can_eject: true,
            },
        ));
        let saved = [NetworkBookmark {
            label: "nas".into(),
            protocol: NetworkProtocol::Smb,
            host: "nas".into(),
            share: "daten".into(),
            username: String::new(),
            domain: String::new(),
        }];
        let theme = Theme::from_file("../../themes/catppuccin-latte.toml").unwrap();
        let mut r = FilesRenderer::new();
        let mut seen: Vec<UiHit> = Vec::new();
        draw(&mut r, &theme, (1000, 420), &places, &saved, &[], None);
        assert!(r.scrollbars[SIDEBAR_SCROLLBAR].is_some());
        loop {
            assert!(r
                .hit_zones
                .iter()
                .any(|(_, h)| *h == UiHit::OpenNetworkDialog));
            seen.extend(r.hit_zones.iter().map(|(_, h)| h.clone()));
            if !r.scroll_sidebar(1) {
                break;
            }
            draw(&mut r, &theme, (1000, 420), &places, &saved, &[], None);
        }
        for p in &places {
            assert!(
                seen.contains(&UiHit::Sidebar(p.path.clone())),
                "{}",
                p.label
            );
        }
        assert!(seen.contains(&UiHit::EjectDrive(0)));
        assert!(seen.contains(&UiHit::ConnectBookmark(0)));

        // With room for everything the list goes back to the top and has no scrollbar.
        draw(&mut r, &theme, (1000, 900), &places, &saved, &[], None);
        assert!(r.scrollbars[SIDEBAR_SCROLLBAR].is_none());
        assert_eq!(r.sidebar_scroll, 0);
    }

    #[test]
    fn context_menu_selection_skips_separators_and_disabled() {
        let mut menu = ContextMenuState {
            anchor_x: 100.0,
            anchor_y: 100.0,
            selected: None,
            entries: vec![
                ContextMenuEntry::Item {
                    action: ContextAction::Open,
                    label: "Öffnen".into(),
                    shortcut: "Enter",
                    enabled: true,
                    danger: false,
                },
                ContextMenuEntry::Separator,
                ContextMenuEntry::Item {
                    action: ContextAction::Paste,
                    label: "Einfügen".into(),
                    shortcut: "Ctrl+V",
                    enabled: false,
                    danger: false,
                },
                ContextMenuEntry::Item {
                    action: ContextAction::Trash,
                    label: "Papierkorb".into(),
                    shortcut: "Entf",
                    enabled: true,
                    danger: true,
                },
            ],
        };

        menu.move_selection(1);
        assert_eq!(menu.selected_action(), Some(ContextAction::Open));

        menu.move_selection(1);
        assert_eq!(menu.selected_action(), Some(ContextAction::Trash));

        menu.move_selection(1);
        assert_eq!(menu.selected_action(), Some(ContextAction::Open));

        menu.move_selection(-1);
        assert_eq!(menu.selected_action(), Some(ContextAction::Trash));
    }

    #[test]
    fn net_field_cycles_appropriately_per_protocol() {
        assert_eq!(NetField::Host.next(NetworkProtocol::Smb), NetField::Share);
        assert_eq!(
            NetField::Share.next(NetworkProtocol::Smb),
            NetField::Username
        );
        assert_eq!(
            NetField::Password.next(NetworkProtocol::Smb),
            NetField::Host
        );
        assert_eq!(NetField::Host.next(NetworkProtocol::Nfs), NetField::Share);
        assert_eq!(NetField::Share.next(NetworkProtocol::Nfs), NetField::Host);
    }
}
