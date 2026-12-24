use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use smithay_client_toolkit::seat::keyboard::Keysym;
use vexel_protocol::{Appearance, Theme};
use vexel_ui::{
    draw_choice_modal, draw_confirm_modal, draw_focus_ring, Canvas, Color, ModalFocus,
    RasterizedGlyph, ScrollbarHit, ScrollbarMetrics, TextAlign, TextEngine, TextInput,
    TextInputDrawResult, TextStyle, UiRect,
};

use crate::editor::{
    char_cells, find_ascii_ci, DiskChange, EditorBuffer, GitLineMark, ProjectEntry, ProjectTree,
    SearchResult, VimMode,
};
use crate::syntax::{tokenize_line, TokenKind};
use crate::tabs::{TabMetrics, TabStrip};

pub const TAB_BAR_H: f32 = 34.0;
pub const STATUS_H: f32 = 26.0;
pub const CMD_BAR_H: f32 = 24.0;
/// Bar above the text that tells of a change of the file by another program.
pub const DISK_NOTICE_H: f32 = 30.0;
pub const SIDEBAR_W: f32 = 210.0;

/// Lines longer than this are drawn without syntax colours: the tokenizer works on whole lines
/// and would otherwise re-scan a multi-megabyte line (minified JS/JSON) on every frame.
const MAX_HIGHLIGHT_LINE_BYTES: usize = 16 * 1024;
/// How far the per-frame bracket match highlight looks for the partner bracket.
const BRACKET_SCAN_BUDGET_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditHit {
    ToggleSidebar,
    ToggleKeyMode,
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
    /// The arrows beside the tabs when there are more than fit.
    ScrollTabsLeft,
    ScrollTabsRight,
    OpenProjectFile(usize),
    ToggleProjectDir(usize),
    SelectSearchHit(usize),
    /// Button of the notice bar: take the file as another program left it.
    ReloadFromDisk,
    /// Button of the notice bar: hide it.
    DismissDiskNotice,
}

/// Asked before a save overwrites something the user has not seen. Enter presses the button in
/// `focus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveQuestion<'a> {
    /// Another program changed the file.
    Changed { focus: DiskChoice },
    /// The new name belongs to another file.
    Exists { path: &'a Path, focus: DiskChoice },
}

/// The ways out of a [`SaveQuestion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskChoice {
    Overwrite,
    Reload,
    Cancel,
}

/// What a key does while a [`SaveQuestion`] is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskKey {
    Answer(DiskChoice),
    /// The ring goes to this button.
    Focus(DiskChoice),
}

impl DiskChoice {
    /// `sym` was pressed with the ring on this button; `can_reload` if the question has all
    /// three. Enter and Space press it, Tab and the arrows move the ring, Escape cancels.
    pub fn handle_key(self, can_reload: bool, sym: Keysym) -> Option<DiskKey> {
        // From left to right.
        let buttons: &[Self] = if can_reload {
            &[Self::Cancel, Self::Reload, Self::Overwrite]
        } else {
            &[Self::Cancel, Self::Overwrite]
        };
        let at = buttons.iter().position(|b| *b == self).unwrap_or(0);
        let last = buttons.len() - 1;
        let next = match sym {
            Keysym::Escape => return Some(DiskKey::Answer(Self::Cancel)),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                return Some(DiskKey::Answer(self))
            }
            Keysym::Tab => (at + 1) % buttons.len(),
            Keysym::ISO_Left_Tab => (at + last) % buttons.len(),
            Keysym::Left => at.saturating_sub(1),
            Keysym::Right => (at + 1).min(last),
            _ => return None,
        };
        Some(DiskKey::Focus(buttons[next]))
    }
}

pub struct ProjectSearchOverlay<'a> {
    pub input: &'a mut TextInput,
    pub result: &'a SearchResult,
    /// The result is that of an earlier query, this one is still running.
    pub searching: bool,
    pub selected: usize,
}

/// A character in the visible part of a line.
struct VisibleChar {
    /// Index and byte offset in the line.
    col: usize,
    byte: usize,
    ch: char,
    /// First cell, counted from the start of the line, and how many it takes.
    cell: usize,
    cells: usize,
}

/// The visible part of a line, `visible_cols` cells from `scroll_col` on.
#[derive(Default)]
struct VisibleLine {
    chars: Vec<VisibleChar>,
    /// Index and cell of what follows the characters looked at: the end of the line, or
    /// something right of the visible part.
    end: (usize, usize),
}

impl VisibleLine {
    /// Only the visible window of the line is kept: collecting the whole line (and indexing
    /// it with `scroll_col`) panicked for every line shorter than the horizontal scroll
    /// offset and cost O(line length) memory per frame.
    fn fill(&mut self, line: &str, scroll_col: usize, visible_cols: usize, tab_width: usize) {
        self.chars.clear();
        self.end = (0, 0);
        for (col, (byte, ch)) in line.char_indices().enumerate() {
            let cell = self.end.1;
            if cell >= scroll_col + visible_cols {
                break;
            }
            let cells = char_cells(ch, cell, tab_width);
            if cell + cells > scroll_col {
                self.chars.push(VisibleChar {
                    col,
                    byte,
                    ch,
                    cell,
                    cells,
                });
            }
            self.end = (col + 1, cell + cells);
        }
    }

    fn get(&self, col: usize) -> Option<&VisibleChar> {
        let first = self.chars.first()?.col;
        self.chars.get(col.checked_sub(first)?)
    }

    /// The cell where character `col` begins; anything left of the visible part is 0,
    /// behind the end of the line every column is one cell.
    fn cell_of(&self, col: usize) -> usize {
        match self.get(col) {
            Some(c) => c.cell,
            None if col < self.end.0 => 0,
            None => self.end.1 + (col - self.end.0),
        }
    }
}

/// The font size of the text in buffer pixels. The limits only guard against nonsense: every
/// size that can be set (8 to 26 pt) has to look different, at every display scale.
fn font_px(font_pt: f32, s: f32) -> f32 {
    (font_pt * s).clamp(8.0, 128.0)
}

struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hit: EditHit,
}

pub struct EditRenderer {
    glyphs: HashMap<(char, bool), RasterizedGlyph>,
    cached_font: String,
    cached_px_tenths: u32,
    pub cell_w: i32,
    pub cell_h: i32,
    pub sidebar_w: i32,
    pub sidebar_visible_rows: usize,
    pub sidebar_row_h: i32,
    pub gutter_w: i32,
    pub editor_y0: i32,
    pub visible_rows: usize,
    pub visible_cols: usize,
    pub editor_scrollbar: Option<ScrollbarMetrics>,
    pub hovered_scrollbar: bool,
    pub hovered_confirm: Option<bool>,
    pub confirm_rects: Option<(UiRect, UiRect)>,
    pub hovered_disk_choice: Option<DiskChoice>,
    /// Overwrite, Reload (if offered) and Cancel of the [`SaveQuestion`] while it is shown.
    disk_choice_rects: Option<(UiRect, Option<UiRect>, UiRect)>,
    pub proj_search_input_draw: Option<TextInputDrawResult>,
    /// The tabs shown in the last frame.
    strip: Option<TabStrip>,
    /// First tab to show if not all fit.
    tab_first: usize,
    /// The user looks at other tabs than the active one, until another one becomes active.
    tabs_scrolled: bool,
    /// Active tab and number of tabs in the last frame.
    tabs_seen: (usize, usize),
    hits: Vec<HitRect>,
}

impl EditRenderer {
    pub fn new() -> Self {
        Self {
            glyphs: HashMap::with_capacity(256),
            cached_font: String::new(),
            cached_px_tenths: 0,
            cell_w: 16,
            cell_h: 32,
            sidebar_w: 0,
            sidebar_visible_rows: 20,
            sidebar_row_h: 22,
            gutter_w: 96,
            editor_y0: 68,
            visible_rows: 24,
            visible_cols: 80,
            editor_scrollbar: None,
            hovered_scrollbar: false,
            hovered_confirm: None,
            confirm_rects: None,
            hovered_disk_choice: None,
            disk_choice_rects: None,
            proj_search_input_draw: None,
            strip: None,
            tab_first: 0,
            tabs_scrolled: false,
            tabs_seen: (0, 0),
            hits: Vec::with_capacity(32),
        }
    }

    pub fn hit_test_scrollbar(
        &self,
        px: f32,
        py: f32,
        scale: f32,
    ) -> Option<(ScrollbarMetrics, ScrollbarHit)> {
        let sb = self.editor_scrollbar?;
        let hit = sb.hit_test(px, py, 5.0 * scale);
        if hit != ScrollbarHit::None {
            Some((sb, hit))
        } else {
            None
        }
    }

    /// The button of the [`SaveQuestion`] under the pointer.
    pub fn disk_choice_at(&self, px: f32, py: f32) -> Option<DiskChoice> {
        let (overwrite, reload, cancel) = self.disk_choice_rects?;
        if overwrite.contains(px, py) {
            Some(DiskChoice::Overwrite)
        } else if reload.is_some_and(|r| r.contains(px, py)) {
            Some(DiskChoice::Reload)
        } else if cancel.contains(px, py) {
            Some(DiskChoice::Cancel)
        } else {
            None
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<EditHit> {
        for h in self.hits.iter().rev() {
            if px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h {
                return Some(h.hit);
            }
        }
        None
    }

    /// Is this on the tab bar (`py` in buffer pixels), and are there more tabs than fit?
    pub fn over_scrollable_tabs(&self, py: f32, scale: f32) -> bool {
        py < TAB_BAR_H * vexel_ui::ui_layout_scale(scale)
            && self.strip.as_ref().is_some_and(|s| s.arrows.is_some())
    }

    /// Shows tabs further right (or left, if negative) in the tab bar. Returns whether that
    /// changed anything.
    pub fn scroll_tabs(&mut self, by: isize) -> bool {
        let Some(strip) = self.strip.as_mut() else {
            return false;
        };
        let Some(first) = strip.scrolled(by) else {
            return false;
        };
        // The wheel may turn several steps before the next frame.
        strip.first = first;
        self.tab_first = first;
        self.tabs_scrolled = true;
        true
    }

    /// Shows the next tabs on the right or left (a click on an arrow).
    pub fn page_tabs(&mut self, right: bool) -> bool {
        let page = self.strip.as_ref().map_or(1, TabStrip::page);
        self.scroll_tabs(if right { page } else { -page })
    }

    pub fn pixel_to_doc(&self, px: f32, py: f32, buf: &EditorBuffer) -> Option<(usize, usize)> {
        if (py as i32) < self.editor_y0 || (px as i32) < self.sidebar_w {
            return None;
        }
        let rel_y = (py as i32 - self.editor_y0).max(0);
        let row = buf.scroll_row + (rel_y / self.cell_h.max(1)) as usize;
        let rel_x = (px as i32 - self.sidebar_w - self.gutter_w).max(0);
        let cell = buf.scroll_col + (rel_x / self.cell_w.max(1)) as usize;
        Some((row, buf.col_for_click(row, cell)))
    }

    fn ensure_atlas(&mut self, text: &mut TextEngine, font: &str, size_px: f32) {
        let key_sz = (size_px * 10.0).round() as u32;
        if self.cached_font != font || self.cached_px_tenths != key_sz {
            self.glyphs.clear();
            self.cached_font = font.to_string();
            self.cached_px_tenths = key_sz;
            let (cw, ch) = text.measure_mono_cell(Some(font), size_px);
            self.cell_w = cw.max(4);
            self.cell_h = ch.max(8);
        }
    }

    fn get_glyph(
        &mut self,
        text: &mut TextEngine,
        ch: char,
        bold: bool,
        size_px: f32,
    ) -> &RasterizedGlyph {
        let key = (ch, bold);
        if !self.glyphs.contains_key(&key) {
            let g = text.rasterize_mono_glyph(ch, Some(&self.cached_font), size_px, bold, false);
            self.glyphs.insert(key, g);
        }
        self.glyphs.get(&key).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        scale: f32,
        font_pt: f32,
        tabs: &[EditorBuffer],
        active_tab: usize,
        sidebar_open: bool,
        project: &ProjectTree,
        collapsed_dirs: &HashSet<PathBuf>,
        sidebar_scroll: usize,
        mut project_search: Option<ProjectSearchOverlay<'_>>,
        cmd_input: &mut TextInput,
        cua_mode: bool,
        dragging_scrollbar: bool,
        confirm_discard: Option<ModalFocus>,
        save_question: Option<SaveQuestion<'_>>,
        hovered: Option<EditHit>,
        status_msg: &str,
    ) {
        self.hits.clear();
        self.editor_scrollbar = None;
        self.confirm_rects = None;
        self.disk_choice_rects = None;
        self.proj_search_input_draw = None;
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(scale);

        let is_light = theme.meta.appearance == Appearance::Light;
        let c_bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(19, 22, 29, 255));
        let c_surf = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let c_title = Color::from_hex_or(&theme.colors.titlebar, Color::rgba(22, 26, 35, 255));
        let c_border = Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255));
        let c_accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let c_text =
            Color::from_hex_or(&theme.colors.text_primary, Color::rgba(232, 236, 244, 255));
        let c_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let c_muted = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let c_ok = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let c_warn = Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255));
        let c_err = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let c_info = Color::from_hex_or(&theme.colors.info, Color::rgba(92, 168, 246, 255));

        let ui_font = Some(theme.typography.ui_font.as_str());
        let mono_font = theme.typography.mono_font.as_str();
        let code_px = font_px(font_pt, s);
        self.ensure_atlas(text, mono_font, code_px);

        canvas.clear(c_bg);

        // 1. Tab Bar
        let tb_h = (TAB_BAR_H * s).round() as i32;
        canvas.fill_rect_fast(0, 0, w, tb_h, c_title);
        canvas.fill_rect_fast(0, tb_h - 1, w, 1, c_border);

        let tab_h = tb_h as f32 - 6.0 * s;
        let tab_y = 3.0 * s;

        // Sidebar toggle button ("≡") on far left of tab bar
        let sb_btn_w = 28.0 * s;
        let sb_btn_x = 6.0 * s;
        if sidebar_open || hovered == Some(EditHit::ToggleSidebar) {
            canvas.fill_rounded_rect(
                sb_btn_x,
                tab_y,
                sb_btn_w,
                tab_h,
                5.0 * s,
                if sidebar_open {
                    c_accent.with_alpha(44)
                } else {
                    c_surf
                },
            );
        }
        text.draw_text(
            canvas,
            "≡",
            sb_btn_x as i32,
            tab_y as i32,
            sb_btn_w as i32,
            tab_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: if sidebar_open { c_accent } else { c_sec },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.hits.push(HitRect {
            x: sb_btn_x,
            y: tab_y,
            w: sb_btn_w,
            h: tab_h,
            hit: EditHit::ToggleSidebar,
        });

        if self.tabs_seen != (active_tab, tabs.len()) {
            self.tabs_seen = (active_tab, tabs.len());
            self.tabs_scrolled = false;
        }
        let widths: Vec<f32> = tabs
            .iter()
            .enumerate()
            .map(|(idx, buf)| {
                let style = TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: idx == active_tab,
                    ..Default::default()
                };
                (text.measure_width(&buf.display_name(), style) + 38.0 * s)
                    .clamp(92.0 * s, 210.0 * s)
            })
            .collect();
        let plus_w = 24.0 * s;
        let arrow_w = 18.0 * s;
        let strip = TabStrip::new(
            &widths,
            self.tab_first,
            (!self.tabs_scrolled).then_some(active_tab),
            TabMetrics {
                left: sb_btn_x + sb_btn_w + 6.0 * s,
                right: w as f32 - 6.0 * s,
                gap: 4.0 * s,
                arrow_w,
                plus_w,
            },
        );
        self.tab_first = strip.first;
        for (idx, &(tx, tw)) in (strip.first..).zip(&strip.tabs) {
            let active = idx == active_tab;
            let name = tabs[idx].display_name();

            let tab_bg = if active {
                c_bg
            } else if hovered == Some(EditHit::SelectTab(idx)) {
                c_surf
            } else {
                Color::rgba(0, 0, 0, 0)
            };
            if tab_bg.a > 0 {
                canvas.fill_rounded_rect(tx, tab_y, tw, tab_h, 6.0 * s, tab_bg);
            }
            if active {
                canvas.fill_rect_fast(
                    tx as i32 + 4,
                    (tb_h - (2.0 * s) as i32).max(0),
                    tw as i32 - 8,
                    (2.0 * s).max(2.0) as i32,
                    c_accent,
                );
            }
            text.draw_text_ellipsized(
                canvas,
                &name,
                (tx + 9.0 * s) as i32,
                tab_y as i32,
                (tw - 28.0 * s) as i32,
                tab_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: active,
                    color: if active { c_text } else { c_sec },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.hits.push(HitRect {
                x: tx,
                y: tab_y,
                w: tw,
                h: tab_h,
                hit: EditHit::SelectTab(idx),
            });

            // Close tab button
            let cx = tx + tw - 20.0 * s;
            let cy = tab_y + (tab_h - 16.0 * s) * 0.5;
            let close_hov = hovered == Some(EditHit::CloseTab(idx));
            if close_hov {
                canvas.fill_rounded_rect(cx, cy, 16.0 * s, 16.0 * s, 4.0 * s, c_err);
            }
            text.draw_text(
                canvas,
                "×",
                cx as i32,
                cy as i32,
                (16.0 * s) as i32,
                (16.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: if close_hov { Color::WHITE } else { c_muted },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            self.hits.push(HitRect {
                x: cx,
                y: cy,
                w: 16.0 * s,
                h: 16.0 * s,
                hit: EditHit::CloseTab(idx),
            });
        }

        if let Some((left, right)) = strip.arrows {
            for (x, label, hit, enabled) in [
                (left, "‹", EditHit::ScrollTabsLeft, strip.can_scroll_left()),
                (
                    right,
                    "›",
                    EditHit::ScrollTabsRight,
                    strip.can_scroll_right(),
                ),
            ] {
                if enabled && hovered == Some(hit) {
                    canvas.fill_rounded_rect(x, tab_y, arrow_w, tab_h, 5.0 * s, c_surf);
                }
                text.draw_text(
                    canvas,
                    label,
                    x as i32,
                    tab_y as i32,
                    arrow_w as i32,
                    tab_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 13.0 * s,
                        bold: true,
                        color: if enabled {
                            c_text
                        } else {
                            c_muted.with_alpha(110)
                        },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                if enabled {
                    self.hits.push(HitRect {
                        x,
                        y: tab_y,
                        w: arrow_w,
                        h: tab_h,
                        hit,
                    });
                }
            }
        }

        // New tab "+" button
        let tx = strip.plus_x;
        self.strip = Some(strip);
        let plus_hov = hovered == Some(EditHit::NewTab);
        canvas.fill_rounded_rect(
            tx,
            tab_y + 2.0 * s,
            plus_w,
            tab_h - 4.0 * s,
            5.0 * s,
            if plus_hov {
                c_surf
            } else {
                Color::rgba(0, 0, 0, 0)
            },
        );
        text.draw_text(
            canvas,
            "+",
            tx as i32,
            tab_y as i32,
            plus_w as i32,
            tab_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.0 * s,
                bold: true,
                color: c_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.hits.push(HitRect {
            x: tx,
            y: tab_y,
            w: plus_w,
            h: tab_h,
            hit: EditHit::NewTab,
        });

        let Some(buf) = tabs.get(active_tab) else {
            return;
        };

        // 2. Optional Collapsible Project File Explorer Sidebar (Ctrl+B)
        let st_h = (STATUS_H * s).round() as i32;
        let cmd_h = (CMD_BAR_H * s).round() as i32;
        let notice_h = if buf.disk_notice.is_some() {
            (DISK_NOTICE_H * s).round() as i32
        } else {
            0
        };
        let editor_y0 = tb_h + notice_h + (4.0 * s) as i32;
        let editor_y1 = (h - st_h - cmd_h).max(editor_y0 + self.cell_h);
        let editor_h = editor_y1 - editor_y0;

        let sidebar_w = if sidebar_open && w > (420.0 * s) as i32 {
            (SIDEBAR_W * s).round() as i32
        } else {
            0
        };
        self.sidebar_w = sidebar_w;

        if sidebar_w > 0 {
            canvas.fill_rect_fast(0, tb_h, sidebar_w, editor_y1 - tb_h, c_title);
            canvas.fill_rect_fast(sidebar_w - 1, tb_h, 1, editor_y1 - tb_h, c_border);
            let hdr_h = (24.0 * s).round() as i32;
            let exp_lbl = vexel_i18n::t("edit.explorer");
            text.draw_text(
                canvas,
                &exp_lbl,
                (10.0 * s) as i32,
                tb_h + (2.0 * s) as i32,
                sidebar_w - (20.0 * s) as i32,
                hdr_h,
                TextStyle {
                    font_family: ui_font,
                    size: 9.5 * s,
                    bold: true,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let row_h = (22.0 * s).round() as i32;
            self.sidebar_row_h = row_h;
            let mut sy = tb_h + hdr_h;
            self.sidebar_visible_rows = (((editor_y1 - sy) / row_h.max(1)) as usize).max(1);
            let active_path = buf.path.as_ref();
            let visible_entries: Vec<(usize, &ProjectEntry)> = project
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    !collapsed_dirs
                        .iter()
                        .any(|d| e.path != *d && e.path.starts_with(d))
                })
                .collect();
            let mut listed_all = true;
            for (idx, entry) in visible_entries.into_iter().skip(sidebar_scroll) {
                if sy + row_h > editor_y1 {
                    listed_all = false;
                    break;
                }
                let is_cur = active_path.map(|p| p == &entry.path).unwrap_or(false);
                let hit_kind = if entry.is_dir {
                    EditHit::ToggleProjectDir(idx)
                } else {
                    EditHit::OpenProjectFile(idx)
                };
                let is_hov = hovered == Some(hit_kind);
                if is_cur {
                    canvas.fill_rect_fast(0, sy, sidebar_w - 1, row_h, c_accent.with_alpha(44));
                } else if is_hov {
                    canvas.fill_rect_fast(0, sy, sidebar_w - 1, row_h, c_surf);
                }
                let indent = ((10.0 + entry.depth as f32 * 12.0) * s).round() as i32;
                let base_name = entry
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&entry.rel_name);
                let label = if entry.is_dir {
                    let chevron = if collapsed_dirs.contains(&entry.path) {
                        "▸"
                    } else {
                        "▾"
                    };
                    format!("{chevron} {base_name}/")
                } else {
                    base_name.to_string()
                };
                text.draw_text_ellipsized(
                    canvas,
                    &label,
                    indent,
                    sy,
                    (sidebar_w - indent - (8.0 * s) as i32).max(20),
                    row_h,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.0 * s,
                        bold: is_cur || entry.is_dir,
                        color: if is_cur {
                            c_accent
                        } else if entry.is_dir {
                            c_sec
                        } else {
                            c_text
                        },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                self.hits.push(HitRect {
                    x: 0.0,
                    y: sy as f32,
                    w: (sidebar_w - 1) as f32,
                    h: row_h as f32,
                    hit: hit_kind,
                });
                sy += row_h;
            }
            if project.cut && listed_all && sy + row_h <= editor_y1 {
                let indent = (10.0 * s).round() as i32;
                text.draw_text_ellipsized(
                    canvas,
                    &vexel_i18n::t("edit.explorer_cut"),
                    indent,
                    sy,
                    (sidebar_w - indent - (8.0 * s) as i32).max(20),
                    row_h,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * s,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            }
        }

        // 2b. Editor Code Canvas + Line Number Gutter + Git Diff Markers
        let digits = buf.lines.len().max(99).to_string().len().max(3);
        let gutter_w = if buf.show_numbers {
            ((digits + 2) as i32 * self.cell_w + (12.0 * s) as i32).max((50.0 * s) as i32)
        } else {
            (10.0 * s) as i32
        };

        let code_x0 = sidebar_w + gutter_w;
        self.editor_y0 = editor_y0;
        self.gutter_w = gutter_w;
        self.visible_rows = ((editor_h / self.cell_h.max(1)) as usize).max(1);
        self.visible_cols =
            (((w - code_x0 - (12.0 * s) as i32) / self.cell_w.max(1)) as usize).max(8);

        if buf.show_numbers {
            canvas.fill_rect_fast(
                sidebar_w,
                tb_h,
                gutter_w - (4.0 * s) as i32,
                editor_y1 - tb_h,
                c_title,
            );
            canvas.fill_rect_fast(
                code_x0 - (4.0 * s) as i32,
                tb_h,
                1,
                editor_y1 - tb_h,
                c_border,
            );
        }

        // 2c. Notice bar: another program changed or deleted the file
        if let Some(change) = buf.disk_notice {
            let bar_x = sidebar_w;
            canvas.fill_rect_fast(bar_x, tb_h, w - bar_x, notice_h, c_surf);
            canvas.fill_rect(
                bar_x as f32,
                tb_h as f32,
                (w - bar_x) as f32,
                notice_h as f32,
                c_warn.with_alpha(46),
            );
            canvas.fill_rect_fast(bar_x, tb_h + notice_h - 1, w - bar_x, 1, c_border);
            canvas.fill_rect_fast(bar_x, tb_h, (3.0 * s).max(2.0) as i32, notice_h - 1, c_warn);

            let btn_style = TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_text,
                align: TextAlign::Center,
                ..Default::default()
            };
            let btn_h = notice_h as f32 - 9.0 * s;
            let btn_y = tb_h as f32 + 4.0 * s;
            // From the right: Dismiss, and Reload if there is a file to load.
            let mut buttons = vec![(
                EditHit::DismissDiskNotice,
                vexel_i18n::t("edit.disk_dismiss"),
            )];
            if change == DiskChange::Modified {
                buttons.push((EditHit::ReloadFromDisk, vexel_i18n::t("edit.disk_reload")));
            }
            let mut right = w as f32 - 12.0 * s;
            for (hit, label) in buttons {
                let bw = text.measure_width(&label, btn_style) + 22.0 * s;
                let bx = right - bw;
                canvas.fill_rounded_rect(
                    bx,
                    btn_y,
                    bw,
                    btn_h,
                    5.0 * s,
                    if hovered == Some(hit) { c_border } else { c_bg },
                );
                canvas.stroke_rounded_rect(bx, btn_y, bw, btn_h, 5.0 * s, 1.0 * s, c_border);
                text.draw_text(
                    canvas,
                    &label,
                    bx as i32,
                    btn_y as i32,
                    bw as i32,
                    btn_h as i32,
                    btn_style,
                );
                self.hits.push(HitRect {
                    x: bx,
                    y: btn_y,
                    w: bw,
                    h: btn_h,
                    hit,
                });
                right = bx - 6.0 * s;
            }
            let msg = match change {
                DiskChange::Modified => vexel_i18n::t("edit.disk_changed"),
                DiskChange::Deleted => vexel_i18n::t("edit.disk_deleted"),
            };
            let msg_x = bar_x + (14.0 * s) as i32;
            text.draw_text_ellipsized(
                canvas,
                &msg,
                msg_x,
                tb_h,
                (right as i32 - msg_x - (8.0 * s) as i32).max(20),
                notice_h,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: c_text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }

        let bar_cursor = buf.has_bar_cursor();
        let vis_range = buf.selection();
        let search_lc = buf.search_query.to_ascii_lowercase();
        let matching_bracket = buf.find_matching_bracket_within(BRACKET_SCAN_BUDGET_BYTES);
        let mut vis = VisibleLine::default();

        let tok_color = |kind: TokenKind| -> Color {
            match kind {
                TokenKind::Normal => c_text,
                TokenKind::Keyword => {
                    if is_light {
                        Color::rgba(147, 51, 234, 255)
                    } else {
                        Color::rgba(198, 120, 221, 255)
                    }
                }
                TokenKind::Type => c_info,
                TokenKind::String => c_ok,
                TokenKind::Comment => c_muted,
                TokenKind::Number => c_warn,
                TokenKind::Macro => c_accent,
            }
        };

        let cur_line_hl = if is_light {
            Color::rgba(15, 23, 42, 12)
        } else {
            Color::rgba(255, 255, 255, 11)
        };
        let sel_hl = c_accent.with_alpha(if is_light { 58 } else { 82 });
        let match_hl = c_warn.with_alpha(92);

        for screen_r in 0..self.visible_rows {
            let doc_r = buf.scroll_row + screen_r;
            let py = editor_y0 + screen_r as i32 * self.cell_h;
            if py + self.cell_h > editor_y1 {
                break;
            }

            if doc_r >= buf.lines.len() {
                // Classic Vim "~" tilde on empty lines beyond EOF
                let g = self.get_glyph(text, '~', false, code_px);
                canvas.blit_alpha_mask(
                    &g.mask,
                    g.width,
                    g.height,
                    sidebar_w + (10.0 * s) as i32 + g.offset_x,
                    py + g.offset_y,
                    c_muted.with_alpha(130),
                );
                continue;
            }

            // Active line highlight
            if doc_r == buf.row {
                canvas.fill_rect_fast(
                    code_x0 - (3.0 * s) as i32,
                    py,
                    w - code_x0 + (3.0 * s) as i32,
                    self.cell_h,
                    cur_line_hl,
                );
            }

            // Line number (absolute or Vim relative!) + Git diff gutter bar
            if buf.show_numbers {
                let num = if buf.relative_numbers && doc_r != buf.row {
                    doc_r.abs_diff(buf.row)
                } else {
                    doc_r + 1
                };
                let num_str = format!("{num:>digits$}");
                let num_col = if doc_r == buf.row { c_accent } else { c_muted };
                let mut nx = sidebar_w + (8.0 * s) as i32;
                for ch in num_str.chars() {
                    if ch != ' ' {
                        let g = self.get_glyph(text, ch, doc_r == buf.row, code_px);
                        canvas.blit_alpha_mask(
                            &g.mask,
                            g.width,
                            g.height,
                            nx + g.offset_x,
                            py + g.offset_y,
                            num_col,
                        );
                    }
                    nx += self.cell_w;
                }

                if let Some(mark) = buf.git_marks.get(&doc_r) {
                    let mark_col = match mark {
                        GitLineMark::Added => c_ok,
                        GitLineMark::Modified => c_warn,
                        GitLineMark::Deleted => c_err,
                    };
                    let bar_w = (3.0 * s).round().max(3.0) as i32;
                    canvas.fill_rect_fast(
                        code_x0 - (4.0 * s) as i32 - bar_w,
                        py + 1,
                        bar_w,
                        self.cell_h - 2,
                        mark_col,
                    );
                }
            }

            let line = &buf.lines[doc_r];
            vis.fill(line, buf.scroll_col, self.visible_cols, buf.tab_width);
            let (cell_w, cell_h) = (self.cell_w, self.cell_h);
            let (first_cell, last_cell) = (buf.scroll_col, buf.scroll_col + self.visible_cols);
            let cell_x = |cell: usize| code_x0 + (cell - first_cell) as i32 * cell_w;
            let highlight = |canvas: &mut Canvas, from: usize, to: usize, color: Color| {
                let (from, to) = (from.max(first_cell), to.min(last_cell));
                if to > from {
                    let width = (to - from) as i32 * cell_w;
                    canvas.fill_rect_fast(cell_x(from), py, width, cell_h, color);
                }
            };
            let tokens = if line.len() <= MAX_HIGHLIGHT_LINE_BYTES {
                tokenize_line(line, buf.lang)
            } else {
                Vec::new()
            };

            // Search match highlights on this line (visible window only)
            if let (false, Some(first), Some(last)) =
                (search_lc.is_empty(), vis.chars.first(), vis.chars.last())
            {
                let q = search_lc.as_bytes();
                let mut from = first.byte.saturating_sub(q.len() - 1);
                while let Some(start) = find_ascii_ci(line.as_bytes(), q, from) {
                    if start > last.byte {
                        break;
                    }
                    from = start + q.len();
                    let hit = vis.chars.partition_point(|c| c.byte < start)
                        ..vis.chars.partition_point(|c| c.byte < from);
                    if let [a, .., b] | [a @ b] = &vis.chars[hit] {
                        highlight(canvas, a.cell, b.cell + b.cells, match_hl);
                    }
                }
            }

            // Visual selection highlight
            if let Some(((r0, c0), (r1, c1))) = vis_range {
                if doc_r >= r0 && doc_r <= r1 {
                    let by_line = buf.mode == VimMode::VisualLine;
                    let from = if by_line || doc_r > r0 {
                        0
                    } else {
                        vis.cell_of(c0)
                    };
                    let to = if by_line || doc_r < r1 {
                        vis.end.1.max(1)
                    } else {
                        vis.cell_of(c1)
                    };
                    highlight(canvas, from, to, sel_hl);
                }
            }

            // Draw characters via pre-cached GlyphAtlas!
            for c in &vis.chars {
                let (doc_c, ch) = (c.col, c.ch);
                // Of a wide character cut off on the left there is no half to draw.
                if ch == ' ' || ch == '\t' || c.cell < first_cell {
                    continue;
                }
                let px = cell_x(c.cell);
                let char_w = c.cells.max(1) as i32 * cell_w;
                let tok = tokens.get(doc_c).copied().unwrap_or(TokenKind::Normal);
                let bold = tok == TokenKind::Keyword;
                let is_block_cursor = doc_r == buf.row
                    && doc_c == buf.col
                    && !bar_cursor
                    && matches!(
                        buf.mode,
                        VimMode::Normal | VimMode::Visual | VimMode::VisualLine
                    );

                let is_match_bracket = matching_bracket == Some((doc_r, doc_c))
                    || (matching_bracket.is_some() && doc_r == buf.row && doc_c == buf.col);

                let fg = if is_block_cursor {
                    c_accent_txt
                } else {
                    tok_color(tok)
                };
                if is_block_cursor {
                    canvas.fill_rect_fast(px, py, char_w, self.cell_h, c_accent);
                } else if is_match_bracket {
                    canvas.fill_rect_fast(px, py, char_w, self.cell_h, c_accent.with_alpha(48));
                    let bt = (1.0 * s).round().max(1.0) as i32;
                    canvas.fill_rect_fast(px, py + self.cell_h - bt, char_w, bt, c_accent);
                }
                let g = self.get_glyph(text, ch, bold, code_px);
                canvas.blit_alpha_mask(
                    &g.mask,
                    g.width,
                    g.height,
                    px + g.offset_x,
                    py + g.offset_y,
                    fg,
                );
            }

            // Draw cursor when on empty/end-of-line or in INSERT mode (bar cursor)
            let cursor_cell = vis.cell_of(buf.col);
            if doc_r == buf.row && (first_cell..last_cell).contains(&cursor_cell) {
                let px = cell_x(cursor_cell);
                if bar_cursor {
                    canvas.fill_rect_fast(
                        px,
                        py + 2,
                        (2.0 * s).max(2.0) as i32,
                        self.cell_h - 4,
                        c_ok,
                    );
                } else if matches!(vis.get(buf.col).map(|c| c.ch), None | Some(' ' | '\t')) {
                    canvas.fill_rect_fast(
                        px,
                        py,
                        self.cell_w,
                        self.cell_h,
                        c_accent.with_alpha(210),
                    );
                }
            }
        }

        // Interactive vertical scrollbar for editor canvas
        if buf.lines.len() > self.visible_rows {
            let sw = 6.0 * s;
            let sx = w as f32 - sw - 3.0 * s;
            if let Some(sb) = ScrollbarMetrics::compute(
                sx,
                editor_y0 as f32,
                sw,
                (editor_h as f32 - 4.0 * s).max(20.0),
                buf.lines.len(),
                self.visible_rows,
                buf.scroll_row,
                24.0 * s,
            ) {
                sb.render(canvas, self.hovered_scrollbar, dragging_scrollbar, theme);
                self.editor_scrollbar = Some(sb);
            }
        }

        // 3. Lualine-Style Statusline (with clickable STD/VIM mode toggle + search match count)
        let st_y = h - st_h - cmd_h;
        canvas.fill_rect_fast(0, st_y, w, st_h, c_surf);
        canvas.fill_rect_fast(0, st_y, w, 1, c_border);

        let keymode_w = (46.0 * s).round() as i32;
        let keymode_lbl = if cua_mode {
            vexel_i18n::t("ux.edit_mode_cua")
        } else {
            vexel_i18n::t("ux.edit_mode_vim")
        };
        let km_hov = hovered == Some(EditHit::ToggleKeyMode);
        canvas.fill_rect_fast(
            0,
            st_y,
            keymode_w,
            st_h,
            if km_hov {
                c_accent
            } else if cua_mode {
                c_info
            } else {
                c_border
            },
        );
        text.draw_text(
            canvas,
            &keymode_lbl,
            0,
            st_y,
            keymode_w,
            st_h,
            TextStyle {
                font_family: Some(mono_font),
                monospace: true,
                size: 10.5 * s,
                bold: true,
                color: if cua_mode || km_hov {
                    Color::rgba(14, 18, 26, 255)
                } else {
                    c_text
                },
                align: TextAlign::Center,
            },
        );
        self.hits.push(HitRect {
            x: 0.0,
            y: st_y as f32,
            w: keymode_w as f32,
            h: st_h as f32,
            hit: EditHit::ToggleKeyMode,
        });

        let mode_bg = match buf.mode {
            VimMode::Normal => c_accent,
            VimMode::Insert => c_ok,
            VimMode::Visual | VimMode::VisualLine => c_warn,
            VimMode::Command | VimMode::Search => c_info,
        };
        let mode_w = (76.0 * s).round() as i32;
        canvas.fill_rect_fast(keymode_w, st_y, mode_w, st_h, mode_bg);
        text.draw_text(
            canvas,
            buf.mode.label(),
            keymode_w,
            st_y,
            mode_w,
            st_h,
            TextStyle {
                font_family: Some(mono_font),
                monospace: true,
                size: 11.0 * s,
                bold: true,
                color: Color::rgba(14, 18, 26, 255),
                align: TextAlign::Center,
            },
        );

        let pending_txt = buf
            .pending_op
            .map(|c| format!("  [{c}..]"))
            .unwrap_or_default();
        let search_stat = if !buf.search_query.is_empty() {
            let (cur_m, tot_m) = buf.search_match_stats();
            format!("  ·  /{} ({cur_m}/{tot_m})", buf.search_query)
        } else {
            String::new()
        };
        let left_info = format!(
            "  {}  ·  {}{}{}{}",
            buf.display_name(),
            buf.lang.label(),
            buf.old_encoding()
                .map(|e| format!("  ·  {e}"))
                .unwrap_or_default(),
            pending_txt,
            search_stat
        );
        text.draw_text_ellipsized(
            canvas,
            &left_info,
            keymode_w + mode_w + 4,
            st_y,
            (w - keymode_w - mode_w - (220.0 * s) as i32).max(80),
            st_h,
            TextStyle {
                font_family: Some(mono_font),
                monospace: true,
                size: 11.0 * s,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let pct = ((buf.row + 1) * 100 / buf.lines.len().max(1)).min(100);
        let right_info = format!(
            "{}Ln {}, Col {}  ·  {}%  ",
            if buf.relative_numbers { "rnu · " } else { "" },
            buf.row + 1,
            buf.col + 1,
            pct
        );
        text.draw_text(
            canvas,
            &right_info,
            (w - (240.0 * s) as i32).max(mode_w),
            st_y,
            (236.0 * s) as i32,
            st_h,
            TextStyle {
                font_family: Some(mono_font),
                monospace: true,
                size: 11.0 * s,
                color: c_sec,
                align: TextAlign::Right,
                ..Default::default()
            },
        );

        // 4. Bottom Command / Search / Status Echo Line
        let cmd_y = h - cmd_h;
        canvas.fill_rect_fast(0, cmd_y, w, cmd_h, c_title);
        if matches!(buf.mode, VimMode::Command | VimMode::Search) {
            let prefix = if buf.mode == VimMode::Command {
                ":"
            } else {
                "/"
            };
            text.draw_text(
                canvas,
                prefix,
                (8.0 * s) as i32,
                cmd_y,
                (14.0 * s) as i32,
                cmd_h,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: 11.5 * s,
                    bold: true,
                    color: c_accent,
                    align: TextAlign::Center,
                },
            );
            cmd_input.focused = true;
            cmd_input.render(
                canvas,
                text,
                22.0 * s,
                cmd_y as f32 + 2.0 * s,
                (w as f32 - 30.0 * s).max(80.0),
                (cmd_h as f32 - 4.0 * s).max(16.0),
                s,
                theme,
                "",
                11.0 * s,
                None,
            );
        } else {
            let echo_txt = if !status_msg.is_empty() {
                status_msg.to_string()
            } else {
                vexel_i18n::t("edit.status_hint")
            };
            let echo_col = if !status_msg.is_empty() {
                c_accent
            } else {
                c_muted
            };
            text.draw_text_ellipsized(
                canvas,
                &echo_txt,
                (10.0 * s) as i32,
                cmd_y,
                w - (20.0 * s) as i32,
                cmd_h,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: 11.0 * s,
                    color: echo_col,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }

        // 5. Floating Project-Wide Search Overlay (Ctrl+Shift+F)
        if let Some(ref mut ps) = project_search {
            let pw = (540.0 * s).min((w as f32) - 48.0 * s).max(260.0);
            let hits = &ps.result.hits;
            let max_vis = hits.len().min(9);
            let row_h = 30.0 * s;
            let hdr_h = 44.0 * s;
            let list_h = (max_vis.max(1) as f32) * row_h;
            // What a search leaves out must not look like "not there".
            let note = if ps.searching {
                None
            } else if ps.result.cut {
                Some(vexel_i18n::t("edit.project_search_cut"))
            } else if ps.result.skipped > 0 {
                Some(vexel_i18n::tf(
                    "edit.project_search_skipped",
                    &[("count", &ps.result.skipped.to_string())],
                ))
            } else {
                None
            };
            let note_h = if note.is_some() { 24.0 * s } else { 0.0 };
            let ph = hdr_h + list_h + note_h + 14.0 * s;
            let px0 = ((w as f32) - pw) * 0.5;
            let py0 = tb_h as f32 + 20.0 * s;

            canvas.fill_rounded_rect(px0, py0, pw, ph, 8.0 * s, c_title.with_alpha(248));
            canvas.stroke_rounded_rect(px0, py0, pw, ph, 8.0 * s, (1.5 * s).max(1.5), c_accent);

            let ps_ph = vexel_i18n::t("edit.project_search_hint");
            ps.input.focused = true;
            let draw_res = ps.input.render(
                canvas,
                text,
                px0 + 10.0 * s,
                py0 + 6.0 * s,
                (pw - 112.0 * s).max(100.0),
                hdr_h - 12.0 * s,
                s,
                theme,
                &ps_ph,
                11.5 * s,
                None,
            );
            self.proj_search_input_draw = Some(draw_res);

            let more = if ps.result.more_hits { "+" } else { "" };
            let cnt = vexel_i18n::tf(
                "ux.edit_matches",
                &[("count", &format!("{}{more}", hits.len()))],
            );
            text.draw_text(
                canvas,
                &cnt,
                (px0 + pw - 96.0 * s) as i32,
                (py0 + 4.0 * s) as i32,
                (84.0 * s) as i32,
                (hdr_h - 6.0 * s) as i32,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: 10.5 * s,
                    color: c_accent,
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            canvas.fill_rect_fast(
                px0 as i32 + 8,
                (py0 + hdr_h) as i32,
                pw as i32 - 16,
                1,
                c_border,
            );

            if let Some(note) = note {
                text.draw_text_ellipsized(
                    canvas,
                    &note,
                    (px0 + 12.0 * s) as i32,
                    (py0 + hdr_h + 6.0 * s + list_h) as i32,
                    (pw - 24.0 * s) as i32,
                    note_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.0 * s,
                        color: c_warn,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            }

            if hits.is_empty() {
                let ps_empty = if ps.input.is_empty() {
                    vexel_i18n::t("edit.project_search_hint")
                } else if ps.searching {
                    vexel_i18n::t("edit.project_searching")
                } else {
                    vexel_i18n::t("edit.project_search_empty")
                };
                text.draw_text(
                    canvas,
                    &ps_empty,
                    (px0 + 12.0 * s) as i32,
                    (py0 + hdr_h + 6.0 * s) as i32,
                    (pw - 24.0 * s) as i32,
                    row_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.0 * s,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            } else {
                let start = ps
                    .selected
                    .saturating_sub(max_vis / 2)
                    .min(hits.len().saturating_sub(max_vis));
                for (vis_i, hit) in hits.iter().enumerate().skip(start).take(max_vis) {
                    let ry = py0 + hdr_h + 6.0 * s + (vis_i - start) as f32 * row_h;
                    let is_sel =
                        vis_i == ps.selected || hovered == Some(EditHit::SelectSearchHit(vis_i));
                    if is_sel {
                        canvas.fill_rounded_rect(
                            px0 + 6.0 * s,
                            ry,
                            pw - 12.0 * s,
                            row_h - 2.0 * s,
                            5.0 * s,
                            c_accent.with_alpha(48),
                        );
                    }
                    let loc_lbl = format!("{}:{}", hit.rel_path, hit.line_idx + 1);
                    text.draw_text_ellipsized(
                        canvas,
                        &loc_lbl,
                        (px0 + 12.0 * s) as i32,
                        ry as i32,
                        (pw * 0.42) as i32,
                        (row_h - 2.0 * s) as i32,
                        TextStyle {
                            font_family: Some(mono_font),
                            monospace: true,
                            size: 10.5 * s,
                            bold: is_sel,
                            color: c_accent,
                            align: TextAlign::Left,
                        },
                    );
                    text.draw_text_ellipsized(
                        canvas,
                        &hit.preview,
                        (px0 + pw * 0.44) as i32,
                        ry as i32,
                        (pw * 0.54 - 12.0 * s) as i32,
                        (row_h - 2.0 * s) as i32,
                        TextStyle {
                            font_family: Some(mono_font),
                            monospace: true,
                            size: 10.5 * s,
                            color: c_text,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    self.hits.push(HitRect {
                        x: px0 + 6.0 * s,
                        y: ry,
                        w: pw - 12.0 * s,
                        h: row_h - 2.0 * s,
                        hit: EditHit::SelectSearchHit(vis_i),
                    });
                }
            }
        }

        // 6. Unsaved Changes Confirmation Modal
        if let Some(focus) = confirm_discard {
            let title = vexel_i18n::t("ux.confirm_unsaved_title");
            let msg = vexel_i18n::t("ux.confirm_unsaved_msg");
            let ok_lbl = vexel_i18n::t("ux.btn_discard");
            let cancel_lbl = vexel_i18n::t("ux.btn_cancel");
            let rects = draw_confirm_modal(
                canvas,
                text,
                w as f32,
                h as f32,
                s,
                theme,
                &title,
                &msg,
                &ok_lbl,
                &cancel_lbl,
                true,
                self.hovered_confirm == Some(true),
                self.hovered_confirm == Some(false),
            );
            focus.draw(canvas, rects.0, rects.1, s, theme);
            self.confirm_rects = Some(rects);
        }

        // 7. Asked before saving over something the user has not seen
        let overwrite_lbl = vexel_i18n::t("edit.disk_overwrite");
        let cancel_lbl = vexel_i18n::t("ux.btn_cancel");
        match save_question {
            Some(SaveQuestion::Changed { focus }) => {
                let name = buf
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let (overwrite, reload, cancel) = draw_choice_modal(
                    canvas,
                    text,
                    w as f32,
                    h as f32,
                    s,
                    theme,
                    &vexel_i18n::t("edit.disk_conflict_title"),
                    &vexel_i18n::tf("edit.disk_conflict_msg", &[("name", &name)]),
                    &overwrite_lbl,
                    &vexel_i18n::t("edit.disk_reload"),
                    &cancel_lbl,
                    true,
                    self.hovered_disk_choice == Some(DiskChoice::Overwrite),
                    self.hovered_disk_choice == Some(DiskChoice::Reload),
                    self.hovered_disk_choice == Some(DiskChoice::Cancel),
                );
                let focused = match focus {
                    DiskChoice::Overwrite => overwrite,
                    DiskChoice::Reload => reload,
                    DiskChoice::Cancel => cancel,
                };
                draw_focus_ring(canvas, focused, s, theme);
                self.disk_choice_rects = Some((overwrite, Some(reload), cancel));
            }
            Some(SaveQuestion::Exists { path, focus }) => {
                let (overwrite, cancel) = draw_confirm_modal(
                    canvas,
                    text,
                    w as f32,
                    h as f32,
                    s,
                    theme,
                    &vexel_i18n::t("edit.exists_title"),
                    &vexel_i18n::tf("edit.exists_msg", &[("path", &path.display().to_string())]),
                    &overwrite_lbl,
                    &cancel_lbl,
                    true,
                    self.hovered_disk_choice == Some(DiskChoice::Overwrite),
                    self.hovered_disk_choice == Some(DiskChoice::Cancel),
                );
                let focused = match focus {
                    DiskChoice::Overwrite => overwrite,
                    _ => cancel,
                };
                draw_focus_ring(canvas, focused, s, theme);
                self.disk_choice_rects = Some((overwrite, None, cancel));
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_buf(buf: &EditorBuffer) -> EditRenderer {
        render_with(buf, None)
    }

    fn render_with(buf: &EditorBuffer, save_question: Option<SaveQuestion<'_>>) -> EditRenderer {
        let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../themes/catppuccin-frappe.toml");
        let theme = Theme::from_file(theme_path).expect("load test theme");
        let mut text = TextEngine::new();
        let mut canvas = Canvas::new(900, 600).expect("alloc canvas");
        let mut renderer = EditRenderer::new();
        let mut cmd_input = TextInput::new();
        renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            1.0,
            12.5,
            std::slice::from_ref(buf),
            0,
            false,
            &ProjectTree::default(),
            &HashSet::new(),
            0,
            None,
            &mut cmd_input,
            false,
            false,
            None,
            save_question,
            None,
            "",
        );
        renderer
    }

    fn render_tabs(r: &mut EditRenderer, tabs: &[EditorBuffer], active: usize, w: u32) {
        let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../themes/catppuccin-frappe.toml");
        r.render(
            &mut Canvas::new(w, 600).expect("alloc canvas"),
            &mut TextEngine::new(),
            &Theme::from_file(theme_path).expect("load test theme"),
            1.0,
            12.5,
            tabs,
            active,
            false,
            &ProjectTree::default(),
            &HashSet::new(),
            0,
            None,
            &mut TextInput::new(),
            false,
            false,
            None,
            None,
            None,
            "",
        );
    }

    #[test]
    fn many_tabs_stay_inside_the_window() {
        let tabs: Vec<EditorBuffer> = (0..15)
            .map(|i| {
                let mut buf = EditorBuffer::new_empty();
                buf.path = Some(format!("/tmp/file-{i}{}.txt", "x".repeat(i)).into());
                buf
            })
            .collect();
        let has = |r: &EditRenderer, hit| r.hits.iter().any(|h| h.hit == hit);
        let mut r = EditRenderer::new();
        for w in [980, 480] {
            for active in [0, 14, 7, 6, 0, 14] {
                render_tabs(&mut r, &tabs, active, w);
                assert!(has(&r, EditHit::SelectTab(active)), "{active} at {w}");
                assert!(has(&r, EditHit::NewTab));
                assert!(r.hits.iter().all(|h| h.x + h.w <= w as f32));
            }
        }
        // The first tab is an arrow or a turn of the wheel away, and stays in view.
        assert!(r.over_scrollable_tabs(5.0, 1.0) && !r.over_scrollable_tabs(300.0, 1.0));
        while has(&r, EditHit::ScrollTabsLeft) {
            assert!(r.page_tabs(false));
            render_tabs(&mut r, &tabs, 14, 480);
        }
        assert!(has(&r, EditHit::SelectTab(0)) && !r.scroll_tabs(-1));
        assert!(r.scroll_tabs(1) && r.scroll_tabs(1));
        render_tabs(&mut r, &tabs, 14, 480);
        assert!(has(&r, EditHit::SelectTab(2)) && !has(&r, EditHit::SelectTab(1)));
        // Until another tab becomes active.
        render_tabs(&mut r, &tabs, 13, 480);
        assert!(has(&r, EditHit::SelectTab(13)));

        render_tabs(&mut r, &tabs[..2], 0, 980);
        assert!(!r.over_scrollable_tabs(5.0, 1.0) && !r.scroll_tabs(1));
    }

    #[test]
    fn disk_notice_bar_and_save_question_have_their_buttons() {
        let hits = |r: &EditRenderer| -> Vec<EditHit> { r.hits.iter().map(|h| h.hit).collect() };
        let mut buf = EditorBuffer::new_empty();
        buf.lines = (0..40).map(|i| format!("line {i}")).collect();
        let plain = render_buf(&buf);
        assert!(!hits(&plain).contains(&EditHit::DismissDiskNotice));

        // The bar pushes the text down by its height and brings Reload and Dismiss.
        buf.disk_notice = Some(DiskChange::Modified);
        let with_bar = render_buf(&buf);
        assert_eq!(
            with_bar.editor_y0,
            plain.editor_y0 + (DISK_NOTICE_H * vexel_ui::ui_layout_scale(1.0)).round() as i32
        );
        assert!(with_bar.visible_rows < plain.visible_rows);
        let bar_hits = hits(&with_bar);
        assert!(bar_hits.contains(&EditHit::ReloadFromDisk));
        assert!(bar_hits.contains(&EditHit::DismissDiskNotice));
        for h in &with_bar.hits {
            if matches!(h.hit, EditHit::ReloadFromDisk | EditHit::DismissDiskNotice) {
                assert!(h.y + h.h <= with_bar.editor_y0 as f32 && h.x + h.w <= 900.0);
                assert_eq!(with_bar.hit_test(h.x + 2.0, h.y + 2.0), Some(h.hit));
                assert_eq!(with_bar.pixel_to_doc(h.x + 2.0, h.y + 2.0, &buf), None);
            }
        }
        // A deleted file cannot be reloaded.
        buf.disk_notice = Some(DiskChange::Deleted);
        let deleted_hits = hits(&render_buf(&buf));
        assert!(!deleted_hits.contains(&EditHit::ReloadFromDisk));
        assert!(deleted_hits.contains(&EditHit::DismissDiskNotice));

        // The question before saving: three buttons side by side, inside the window.
        assert_eq!(with_bar.disk_choice_at(450.0, 300.0), None);
        let focus = DiskChoice::Cancel;
        let asked = render_with(&buf, Some(SaveQuestion::Changed { focus }));
        let (overwrite, reload, cancel) = asked.disk_choice_rects.expect("question is shown");
        let reload = reload.expect("there is a file to reload");
        assert!(cancel.x >= 0.0 && cancel.x + cancel.w <= reload.x);
        assert!(reload.x + reload.w <= overwrite.x && overwrite.x + overwrite.w <= 900.0);
        for (rect, choice) in [
            (overwrite, DiskChoice::Overwrite),
            (reload, DiskChoice::Reload),
            (cancel, DiskChoice::Cancel),
        ] {
            let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            assert_eq!(asked.disk_choice_at(x, y), Some(choice));
        }
        assert_eq!(asked.disk_choice_at(5.0, 5.0), None);

        // The name of another file: overwrite it or not, nothing to reload.
        let asked = render_with(
            &buf,
            Some(SaveQuestion::Exists {
                path: Path::new("/tmp/other.txt"),
                focus,
            }),
        );
        let (overwrite, reload, cancel) = asked.disk_choice_rects.expect("question is shown");
        assert!(reload.is_none());
        for (rect, choice) in [
            (overwrite, DiskChoice::Overwrite),
            (cancel, DiskChoice::Cancel),
        ] {
            let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
            assert_eq!(asked.disk_choice_at(x, y), Some(choice));
        }
    }

    #[test]
    fn enter_alone_never_overwrites_a_changed_file() {
        use DiskChoice::{Cancel, Overwrite, Reload};
        use DiskKey::{Answer, Focus};
        let start = Cancel;
        for can_reload in [true, false] {
            for sym in [Keysym::Return, Keysym::KP_Enter, Keysym::space] {
                assert_eq!(start.handle_key(can_reload, sym), Some(Answer(Cancel)));
                assert_eq!(
                    Overwrite.handle_key(can_reload, sym),
                    Some(Answer(Overwrite))
                );
            }
            let escape = Overwrite.handle_key(can_reload, Keysym::Escape);
            assert_eq!(escape, Some(Answer(Cancel)));
            assert_eq!(start.handle_key(can_reload, Keysym::s), None);
            // Tab goes around, the arrows stop at the ends.
            let around = Overwrite.handle_key(can_reload, Keysym::Tab);
            assert_eq!(around, Some(Focus(Cancel)));
            let back = Cancel.handle_key(can_reload, Keysym::ISO_Left_Tab);
            assert_eq!(back, Some(Focus(Overwrite)));
            let end = Overwrite.handle_key(can_reload, Keysym::Right);
            assert_eq!(end, Some(Focus(Overwrite)));
        }
        assert_eq!(Cancel.handle_key(true, Keysym::Right), Some(Focus(Reload)));
        assert_eq!(
            Cancel.handle_key(false, Keysym::Tab),
            Some(Focus(Overwrite))
        );
        assert_eq!(
            Overwrite.handle_key(true, Keysym::Left),
            Some(Focus(Reload))
        );
    }

    #[test]
    fn every_font_size_looks_different() {
        let mut text = TextEngine::new();
        for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
            let mut r = EditRenderer::new();
            let mut sizes = Vec::new();
            for pt in 8..=26 {
                let px = font_px(pt as f32, vexel_ui::ui_layout_scale(scale));
                r.ensure_atlas(&mut text, "monospace", px);
                sizes.push((r.cached_px_tenths, r.cell_w, r.cell_h));
            }
            for pair in sizes.windows(2) {
                assert!(pair[0].0 < pair[1].0, "scale {scale}: {sizes:?}");
                assert!(pair[0].1 <= pair[1].1 && pair[0].2 <= pair[1].2);
            }
            // Not just in the numbers: noticeably smaller cells at the small end.
            assert!(sizes[0].2 + 3 <= sizes[4].2, "scale {scale}: {sizes:?}");
        }
    }

    #[test]
    fn the_visible_part_of_a_line_is_measured_in_cells() {
        let mut vis = VisibleLine::default();
        let shown = |v: &VisibleLine| -> Vec<(char, usize)> {
            v.chars.iter().map(|c| (c.ch, c.cell)).collect()
        };
        vis.fill("\ta日b", 0, 80, 4);
        assert_eq!(shown(&vis), [('\t', 0), ('a', 4), ('日', 5), ('b', 7)]);
        assert_eq!(vis.cell_of(4), 8, "the cursor behind the end");
        assert_eq!(vis.cell_of(6), 10);
        // Scrolled into the wide character, and cut on the right.
        vis.fill("\ta日bcd", 6, 2, 4);
        assert_eq!(shown(&vis), [('日', 5), ('b', 7)]);
        assert_eq!(vis.cell_of(0), 0);
        assert!(vis.cell_of(5) >= 8);
        // Scrolled past the end.
        vis.fill("ab", 10, 80, 4);
        assert!(vis.chars.is_empty());
        assert_eq!(vis.cell_of(2), 2);
    }

    #[test]
    fn a_click_finds_the_character_that_is_drawn_there() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = vec!["\tab".into(), "日本".into()];
        let r = render_buf(&buf);
        let at = |row: i32, cell: i32| {
            let x = r.sidebar_w + r.gutter_w + cell * r.cell_w + r.cell_w / 2;
            let y = r.editor_y0 + row * r.cell_h + r.cell_h / 2;
            r.pixel_to_doc(x as f32, y as f32, &buf)
        };
        assert_eq!(at(0, 3), Some((0, 0)));
        assert_eq!(at(0, 4), Some((0, 1)));
        assert_eq!(at(0, 40), Some((0, 3)));
        assert_eq!(at(1, 3), Some((1, 1)));
        assert_eq!(
            at(9, 3),
            Some((9, 1)),
            "below the text: the last line's column"
        );
    }

    /// Scrolling right on a long line used to panic (`chars[scroll_col..end]` with
    /// `scroll_col > end`) as soon as a shorter line was on screen: End on a long line killed
    /// the editor together with every unsaved buffer.
    #[test]
    fn horizontal_scroll_past_short_lines_does_not_panic() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = vec!["short".into(), "x".repeat(600), String::new(), "äöü".into()];
        buf.row = 1;
        buf.move_line_end();
        buf.ensure_visible(20, 80);
        assert!(buf.scroll_col > 5);
        buf.search_query = "x".into();
        buf.visual_anchor = Some((0, 2));
        buf.mode = VimMode::Visual;
        render_buf(&buf);
    }
}
