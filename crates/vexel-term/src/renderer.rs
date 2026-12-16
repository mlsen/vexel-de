use std::collections::HashMap;

use vexel_protocol::{CursorStyle, TerminalConfig, Theme};
use vexel_ui::{
    draw_confirm_modal, Canvas, Color, RasterizedGlyph, ScrollbarHit, ScrollbarMetrics, TextAlign,
    TextEngine, TextInput, TextInputDrawResult, TextStyle, UiRect,
};

use crate::grid::{GridPos, SearchMatch, TermColor, TerminalGrid, WIDE_SPACER};
use crate::palette::TerminalPalette;
use crate::split::{DividerLayout, PaneId, PaneLayout, PaneRect, SplitId, SplitNode};

pub const TABBAR_HEIGHT_LOGICAL: i32 = 30;
pub const GRID_PAD_X_LOGICAL: i32 = 10;
pub const SPLIT_DIVIDER_LOGICAL: i32 = 2;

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
#[allow(clippy::enum_variant_names)]
pub enum TabBarHit {
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
    Settings,
}

pub struct GlyphAtlas {
    font_family: String,
    size_tenths: u32,
    line_height_hundredths: u32,
    pub cell_w: i32,
    pub cell_h: i32,
    pub glyph_y_offset: i32,
    cache: HashMap<(char, bool, bool), RasterizedGlyph>,
}

impl GlyphAtlas {
    pub fn new() -> Self {
        Self {
            font_family: String::new(),
            size_tenths: 0,
            line_height_hundredths: 100,
            cell_w: 14,
            cell_h: 28,
            glyph_y_offset: 0,
            cache: HashMap::with_capacity(256),
        }
    }

    pub fn ensure_metrics(
        &mut self,
        text: &mut TextEngine,
        font_family: &str,
        size_px: f32,
        line_height: f32,
    ) {
        let tenths = (size_px * 10.0).round() as u32;
        let lh = (line_height.clamp(0.85, 1.60) * 100.0).round() as u32;
        if self.size_tenths == tenths
            && self.line_height_hundredths == lh
            && self.font_family == font_family
        {
            return;
        }
        self.font_family = font_family.to_string();
        self.size_tenths = tenths;
        self.line_height_hundredths = lh;
        self.cache.clear();

        let (cw, ch) = text.measure_mono_cell(Some(font_family), size_px);
        self.cell_w = cw.max(8);
        let scaled_h = ((ch as f32) * (lh as f32 / 100.0)).round() as i32;
        self.cell_h = scaled_h.max(12);
        self.glyph_y_offset = (self.cell_h - ch) / 2;
        // Glyphs are rasterized lazily on first render in `get_or_rasterize`
        // to avoid a 94-glyph startup / font-zoom stall.
    }

    pub fn get_or_rasterize(
        &mut self,
        text: &mut TextEngine,
        ch: char,
        size_px: f32,
        bold: bool,
        italic: bool,
    ) -> &RasterizedGlyph {
        let key = (ch, bold, italic);
        if !self.cache.contains_key(&key) {
            if self.cache.len() >= 4096 {
                self.cache.clear();
            }
            let g = text.rasterize_mono_glyph(ch, Some(&self.font_family), size_px, bold, italic);
            self.cache.insert(key, g);
        }
        self.cache.get(&key).unwrap()
    }
}

pub struct SearchOverlay<'a> {
    pub input: &'a mut TextInput,
    pub matches: &'a [SearchMatch],
    pub active_idx: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermMenuAction {
    Copy,
    Paste,
    SplitH,
    SplitV,
    Search,
    Settings,
    ClosePane,
}

#[derive(Debug, Clone, Copy)]
pub struct TermContextMenu {
    pub x: f64,
    pub y: f64,
    pub pane_id: PaneId,
    pub has_selection: bool,
}

pub struct TermRenderer {
    pub atlas: GlyphAtlas,
    pub tab_hits: Vec<(Rect, TabBarHit)>,
    pub hovered_tab: Option<TabBarHit>,
    pub hovered_divider: Option<SplitId>,
    pub hovered_scrollbar: Option<PaneId>,
    pub hovered_menu: Option<TermMenuAction>,
    pub hovered_confirm: Option<bool>,
    pub render_scale: f32,
    pub padding_logical: i32,
    pub pane_layouts: Vec<PaneLayout>,
    pub divider_layouts: Vec<DividerLayout>,
    pub pane_scrollbars: Vec<(PaneId, ScrollbarMetrics)>,
    pub search_input_draw: Option<TextInputDrawResult>,
    pub menu_rect: Option<UiRect>,
    pub menu_hits: Vec<(UiRect, TermMenuAction)>,
    pub confirm_rects: Option<(UiRect, UiRect)>,
}

impl TermRenderer {
    pub fn new() -> Self {
        Self {
            atlas: GlyphAtlas::new(),
            tab_hits: Vec::new(),
            hovered_tab: None,
            hovered_divider: None,
            hovered_scrollbar: None,
            hovered_menu: None,
            hovered_confirm: None,
            render_scale: 2.0,
            padding_logical: GRID_PAD_X_LOGICAL,
            pane_layouts: Vec::new(),
            divider_layouts: Vec::new(),
            pane_scrollbars: Vec::new(),
            search_input_draw: None,
            menu_rect: None,
            menu_hits: Vec::new(),
            confirm_rects: None,
        }
    }

    pub fn divider_px(buf_scale: f32) -> i32 {
        (SPLIT_DIVIDER_LOGICAL as f32 * vexel_ui::ui_layout_scale(buf_scale))
            .round()
            .max(2.0) as i32
    }

    /// `phys_w`×`phys_h` is the buffer size the window renders into.
    pub fn content_bounds_phys(phys_w: u32, phys_h: u32, buf_scale: f32) -> PaneRect {
        let phys_w = phys_w as i32;
        let phys_h = phys_h as i32;
        let tab_h =
            (TABBAR_HEIGHT_LOGICAL as f32 * vexel_ui::ui_layout_scale(buf_scale)).round() as i32;
        PaneRect {
            x: 0,
            y: tab_h,
            w: phys_w.max(1),
            h: (phys_h - tab_h).max(1),
        }
    }

    pub fn ensure_font_metrics(
        &mut self,
        text: &mut TextEngine,
        theme: &Theme,
        term_cfg: &TerminalConfig,
        font_pt: f32,
        buf_scale: f32,
    ) {
        self.padding_logical = term_cfg.padding.clamp(0, 32);
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let size_px = (font_pt * s).clamp(14.0, 64.0);
        let font_family = term_cfg
            .font_family
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&theme.typography.mono_font);
        self.atlas
            .ensure_metrics(text, font_family, size_px, term_cfg.line_height);
    }

    pub fn compute_layout_for_tree(
        tree: &SplitNode,
        phys_w: u32,
        phys_h: u32,
        buf_scale: f32,
    ) -> (Vec<PaneLayout>, Vec<DividerLayout>) {
        let bounds = Self::content_bounds_phys(phys_w, phys_h, buf_scale);
        let div_px = Self::divider_px(buf_scale);
        let mut panes = Vec::new();
        let mut dividers = Vec::new();
        tree.layout(bounds, div_px, &mut panes, &mut dividers);
        (panes, dividers)
    }

    pub fn min_pane_size_phys(&self, buf_scale: f32) -> (i32, i32) {
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let pad_x = (self.padding_logical as f32 * s).round() as i32;
        let pad_y = ((self.padding_logical * 4 / 5) as f32 * s).round() as i32;
        let sb_reserve = (8.0 * s).round() as i32;
        let min_w = pad_x * 2 + sb_reserve + self.atlas.cell_w * 10;
        let min_h = pad_y * 2 + self.atlas.cell_h * 2;
        (min_w, min_h)
    }

    pub fn compute_grid_dims_for_rect(&self, rect: PaneRect, buf_scale: f32) -> (usize, usize) {
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let pad_x = (self.padding_logical as f32 * s).round() as i32;
        let pad_y = ((self.padding_logical * 4 / 5) as f32 * s).round() as i32;
        let sb_reserve = (8.0 * s).round() as i32;

        let usable_w = (rect.w - pad_x * 2 - sb_reserve).max(self.atlas.cell_w * 10);
        let usable_h = (rect.h - pad_y * 2).max(self.atlas.cell_h * 2);

        let cols = (usable_w / self.atlas.cell_w).max(10) as usize;
        let rows = (usable_h / self.atlas.cell_h).max(2) as usize;
        (cols, rows)
    }

    pub fn hit_test_divider(&self, logical_x: f64, logical_y: f64) -> Option<DividerLayout> {
        let px = (logical_x * self.render_scale as f64).round() as i32;
        let py = (logical_y * self.render_scale as f64).round() as i32;
        let margin = (4.0 * self.render_scale).round().max(4.0) as i32;
        self.divider_layouts
            .iter()
            .copied()
            .find(|div| div.hit_test(px, py, margin))
    }

    pub fn hit_test_pane(&self, logical_x: f64, logical_y: f64) -> Option<PaneId> {
        let px = (logical_x * self.render_scale as f64).round() as i32;
        let py = (logical_y * self.render_scale as f64).round() as i32;
        self.pane_layouts
            .iter()
            .find(|p| p.rect.contains(px, py))
            .map(|p| p.pane_id)
    }

    pub fn pixel_to_cell_in_pane(
        &self,
        pane_id: PaneId,
        logical_x: f64,
        logical_y: f64,
        cols: usize,
        rows: usize,
    ) -> Option<GridPos> {
        let px = (logical_x * self.render_scale as f64).round() as i32;
        let py = (logical_y * self.render_scale as f64).round() as i32;
        let s = vexel_ui::ui_layout_scale(self.render_scale);
        let pad_x = (self.padding_logical as f32 * s).round() as i32;
        let pad_y = ((self.padding_logical * 4 / 5) as f32 * s).round() as i32;
        let rect = self
            .pane_layouts
            .iter()
            .find(|p| p.pane_id == pane_id)?
            .rect;
        if py < rect.y {
            return None;
        }
        let ox = rect.x + pad_x;
        let oy = rect.y + pad_y;
        let col = ((px - ox).max(0) / self.atlas.cell_w.max(1)) as usize;
        let row = ((py - oy).max(0) / self.atlas.cell_h.max(1)) as usize;
        Some(GridPos {
            row: row.min(rows.saturating_sub(1)),
            col: col.min(cols.saturating_sub(1)),
        })
    }

    pub fn hit_test_tabbar(&self, logical_x: f64, logical_y: f64) -> Option<TabBarHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in &self.tab_hits {
            if rect.contains(logical_x * s, logical_y * s) {
                return Some(*hit);
            }
        }
        None
    }

    pub fn hit_test_scrollbar(
        &self,
        logical_x: f64,
        logical_y: f64,
    ) -> Option<(PaneId, ScrollbarMetrics, ScrollbarHit)> {
        let px = (logical_x * self.render_scale as f64) as f32;
        let py = (logical_y * self.render_scale as f64) as f32;
        let slop = 4.0 * self.render_scale;
        for &(pane_id, sb) in &self.pane_scrollbars {
            let hit = sb.hit_test(px, py, slop);
            if hit != ScrollbarHit::None {
                return Some((pane_id, sb, hit));
            }
        }
        None
    }

    pub fn hit_test_menu(&self, logical_x: f64, logical_y: f64) -> Option<TermMenuAction> {
        let px = (logical_x * self.render_scale as f64) as f32;
        let py = (logical_y * self.render_scale as f64) as f32;
        self.menu_hits
            .iter()
            .find(|(r, _)| r.contains(px, py))
            .map(|(_, act)| *act)
    }

    pub fn pane_rect(&self, pane_id: PaneId) -> Option<PaneRect> {
        self.pane_layouts
            .iter()
            .find(|p| p.pane_id == pane_id)
            .map(|p| p.rect)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        term_cfg: &TerminalConfig,
        palette: &TerminalPalette,
        tab_titles: &[String],
        active_tab: usize,
        tree: &SplitNode,
        panes: &[(PaneId, &TerminalGrid)],
        active_pane: PaneId,
        dragging_divider: Option<SplitId>,
        dragging_scrollbar: Option<PaneId>,
        mut search: Option<SearchOverlay<'_>>,
        context_menu: Option<TermContextMenu>,
        show_close_confirm: bool,
        font_pt: f32,
        active_profile: &str,
        window_focused: bool,
        buf_scale: f32,
    ) {
        self.tab_hits.clear();
        self.pane_layouts.clear();
        self.divider_layouts.clear();
        self.pane_scrollbars.clear();
        self.search_input_draw = None;
        self.menu_rect = None;
        self.menu_hits.clear();
        self.confirm_rects = None;
        self.render_scale = buf_scale;

        let Some(&(_, grid)) = panes
            .iter()
            .find(|&&(id, _)| id == active_pane)
            .or_else(|| panes.first())
        else {
            return;
        };

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let size_px = (font_pt * s).clamp(14.0, 64.0);

        self.padding_logical = term_cfg.padding.clamp(0, 32);
        let mono_font = term_cfg
            .font_family
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .unwrap_or(&theme.typography.mono_font)
            .to_string();
        self.atlas
            .ensure_metrics(text, &mono_font, size_px, term_cfg.line_height);

        // Clear full terminal background
        canvas.clear(palette.bg);

        // 1. Sleek Top Tab Bar
        let tab_h = (TABBAR_HEIGHT_LOGICAL as f32 * s).round() as i32;
        canvas.fill_rect_fast(0, 0, w, tab_h, palette.tabbar_bg);
        canvas.fill_rect_fast(
            0,
            tab_h - (1.0 * s).round().max(1.0) as i32,
            w,
            (1.0 * s).round().max(1.0) as i32,
            palette.border,
        );

        let ui_font = theme.typography.ui_font.clone();
        let tab_sz = (12.0 * s).clamp(11.0, 32.0);
        let meta_sz = (10.5 * s).clamp(10.0, 26.0);

        // Right-aligned gear button (Ctrl+, App Settings) + live terminal telemetry pill
        let gear_w = (26.0 * s).round() as i32;
        let gear_y = (3.0 * s).round() as i32;
        let gear_h = (tab_h - (6.0 * s).round() as i32).max(16);
        let gear_rect = Rect {
            x: w - gear_w - (6.0 * s).round() as i32,
            y: gear_y,
            w: gear_w,
            h: gear_h,
        };
        if self.hovered_tab == Some(TabBarHit::Settings) {
            canvas.fill_rounded_rect(
                gear_rect.x as f32,
                gear_rect.y as f32,
                gear_rect.w as f32,
                gear_rect.h as f32,
                (4.0 * s).clamp(3.0, 8.0),
                palette.tab_hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "⚙",
            gear_rect.x,
            gear_rect.y,
            gear_rect.w,
            gear_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (13.0 * s).clamp(11.0, 32.0),
                bold: false,
                color: if self.hovered_tab == Some(TabBarHit::Settings) {
                    palette.fg
                } else {
                    palette.text_sec
                },
                align: TextAlign::Center,
            },
        );
        self.tab_hits.push((gear_rect, TabBarHit::Settings));

        let prof_prefix =
            if !active_profile.is_empty() && !active_profile.eq_ignore_ascii_case("Default") {
                format!("{active_profile}  ·  ")
            } else {
                String::new()
            };
        let meta_txt = if grid.scroll_offset > 0 {
            format!(
                "{prof_prefix}↑ {}  ·  {}×{}  ·  {:.0}pt",
                grid.scroll_offset, grid.cols, grid.rows, font_pt
            )
        } else {
            format!(
                "{prof_prefix}{}×{}  ·  {:.0}pt",
                grid.cols, grid.rows, font_pt
            )
        };
        let meta_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: meta_sz,
            bold: grid.scroll_offset > 0,
            color: if grid.scroll_offset > 0 {
                palette.accent
            } else {
                palette.text_sec
            },
            align: TextAlign::Right,
        };
        let meta_w =
            (text.measure_width(&meta_txt, meta_style).ceil() as i32 + (12.0 * s) as i32).max(90);
        let meta_x = gear_rect.x - meta_w - (6.0 * s).round() as i32;
        if w > meta_w + gear_w + (150.0 * s) as i32 {
            text.draw_text(canvas, &meta_txt, meta_x, 0, meta_w, tab_h, meta_style);
        }

        // Tabs + "+" New Tab button
        let mut tx = (6.0 * s).round() as i32;
        let tab_y = (3.0 * s).round() as i32;
        let item_h = (tab_h - (6.0 * s).round() as i32).max(16);
        let tab_gap = (4.0 * s).round() as i32;
        let plus_w = (26.0 * s).round() as i32;
        let max_tabs_right = (meta_x - plus_w - (12.0 * s).round() as i32).max(tx + 80);
        let avail_tabs_w = (max_tabs_right - tx).max(60);
        let tab_count = tab_titles.len().max(1);
        let tab_w = ((avail_tabs_w - tab_gap * (tab_count as i32 - 1)) / tab_count as i32)
            .clamp((96.0 * s).round() as i32, (200.0 * s).round() as i32);
        let tab_r = (4.0 * s).clamp(3.0, 8.0);

        for (idx, title) in tab_titles.iter().enumerate() {
            if tx + (70.0 * s) as i32 > max_tabs_right {
                break;
            }
            let w_clamped = tab_w.min(max_tabs_right - tx);
            let rect = Rect {
                x: tx,
                y: tab_y,
                w: w_clamped,
                h: item_h,
            };
            let is_active = idx == active_tab;
            let is_hover = self.hovered_tab == Some(TabBarHit::SelectTab(idx));

            if is_active {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tab_r,
                    palette.tab_active_bg,
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tab_r,
                    (1.0 * s).max(1.0),
                    palette.border,
                );
                // Crisp accent bottom underline on active tab
                let bar_h = (2.0 * s).round().max(2.0);
                canvas.fill_rounded_rect(
                    rect.x as f32 + (8.0 * s),
                    (rect.y + rect.h) as f32 - bar_h,
                    (rect.w as f32 - (16.0 * s)).max(8.0),
                    bar_h,
                    bar_h * 0.5,
                    palette.accent,
                );
            } else if is_hover {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tab_r,
                    palette.tab_hover_bg,
                );
            }

            let close_w = (20.0 * s).round() as i32;
            let close_rect = Rect {
                x: rect.x + rect.w - close_w - (3.0 * s).round() as i32,
                y: rect.y + (2.0 * s).round() as i32,
                w: close_w,
                h: (rect.h - (4.0 * s).round() as i32).max(12),
            };
            if self.hovered_tab == Some(TabBarHit::CloseTab(idx)) {
                canvas.fill_rounded_rect(
                    close_rect.x as f32,
                    close_rect.y as f32,
                    close_rect.w as f32,
                    close_rect.h as f32,
                    (3.0 * s).clamp(2.0, 6.0),
                    palette.tab_hover_bg,
                );
            }

            let lbl_x = rect.x + (9.0 * s).round() as i32;
            let lbl_w = (close_rect.x - lbl_x - (4.0 * s).round() as i32).max(12);
            text.draw_text_ellipsized(
                canvas,
                title,
                lbl_x,
                rect.y,
                lbl_w,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: tab_sz,
                    bold: is_active,
                    color: if is_active {
                        palette.fg
                    } else {
                        palette.text_sec
                    },
                    align: TextAlign::Left,
                },
            );

            text.draw_text(
                canvas,
                "×",
                close_rect.x,
                close_rect.y,
                close_rect.w,
                close_rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: tab_sz,
                    bold: false,
                    color: palette.text_sec,
                    align: TextAlign::Center,
                },
            );

            // Push close hit BEFORE select hit so clicking '×' wins!
            self.tab_hits.push((close_rect, TabBarHit::CloseTab(idx)));
            self.tab_hits.push((rect, TabBarHit::SelectTab(idx)));
            tx += w_clamped + tab_gap;
        }

        // "+" New Tab Button
        let plus_rect = Rect {
            x: tx + (2.0 * s).round() as i32,
            y: tab_y,
            w: plus_w,
            h: item_h,
        };
        if self.hovered_tab == Some(TabBarHit::NewTab) {
            canvas.fill_rounded_rect(
                plus_rect.x as f32,
                plus_rect.y as f32,
                plus_rect.w as f32,
                plus_rect.h as f32,
                tab_r,
                palette.tab_hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "+",
            plus_rect.x,
            plus_rect.y,
            plus_rect.w,
            plus_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (tab_sz * 1.15),
                bold: true,
                color: palette.text_sec,
                align: TextAlign::Center,
            },
        );
        self.tab_hits.push((plus_rect, TabBarHit::NewTab));

        // 2. Terminal Cell Grid(s) — arbitrary 2D binary split-pane layout!
        let pad_x = (self.padding_logical as f32 * s).round() as i32;
        let pad_y = ((self.padding_logical * 4 / 5) as f32 * s).round() as i32;
        let content_bounds = PaneRect {
            x: 0,
            y: tab_h,
            w: w.max(1),
            h: (h - tab_h).max(1),
        };
        let div_px = Self::divider_px(buf_scale);
        tree.layout(
            content_bounds,
            div_px,
            &mut self.pane_layouts,
            &mut self.divider_layouts,
        );

        let cw = self.atlas.cell_w;
        let ch = self.atlas.cell_h;
        let multi_pane = self.pane_layouts.len() > 1;

        for pane_layout in &self.pane_layouts {
            let Some(&(_, p_grid)) = panes.iter().find(|&&(id, _)| id == pane_layout.pane_id)
            else {
                continue;
            };
            let rect = pane_layout.rect;
            let ox = rect.x + pad_x;
            let oy = rect.y + pad_y;
            let slot_right = rect.right();
            let slot_bottom = rect.bottom();

            let is_active_pane = pane_layout.pane_id == active_pane;
            let pane_focused = window_focused && is_active_pane;

            if multi_pane && is_active_pane {
                let bar_h = (2.0 * s).round().max(2.0) as i32;
                canvas.fill_rect_fast(rect.x, rect.y, rect.w, bar_h, palette.accent);
            }

            let cursor_vis = p_grid.cursor_visible && p_grid.scroll_offset == 0;
            let pane_search = if is_active_pane {
                search.as_ref()
            } else {
                None
            };
            let effective_cursor_style = match p_grid.cursor_shape_override {
                Some(1 | 2) => CursorStyle::Block,
                Some(3 | 4) => CursorStyle::Underline,
                Some(5 | 6) => CursorStyle::Beam,
                _ => term_cfg.cursor_style,
            };

            // Pre-index search matches for visible rows (O(matches) once instead of O(rows*cols*matches))
            let mut row_matches: Vec<(usize, usize, bool)> = Vec::new();

            for row in 0..p_grid.rows {
                let Some(line) = p_grid.visible_row(row) else {
                    continue;
                };
                let cell_y = oy + (row as i32) * ch;
                if cell_y + ch > slot_bottom {
                    break;
                }
                let abs_line = p_grid.abs_line_for_visible_row(row);
                row_matches.clear();
                if let Some(so) = pane_search {
                    for (mi, m) in so.matches.iter().enumerate() {
                        if m.abs_line == abs_line {
                            row_matches.push((m.col_start, m.col_end, mi == so.active_idx));
                        }
                    }
                }

                for (col, &cell) in line.iter().enumerate().take(p_grid.cols) {
                    let cell_x = ox + (col as i32) * cw;
                    if cell_x + cw > slot_right {
                        break;
                    }

                    let is_cursor =
                        cursor_vis && row == p_grid.cursor_row && col == p_grid.cursor_col;
                    // Right half of a double-width character: the left cell painted
                    // background and glyph across both columns already.
                    let is_spacer = cell.ch == WIDE_SPACER
                        && col > 0
                        && line[col - 1].ch != WIDE_SPACER
                        && line[col - 1].ch != ' ';
                    if is_spacer && !is_cursor {
                        continue;
                    }
                    let is_wide = cell.ch != WIDE_SPACER
                        && line.get(col + 1).is_some_and(|n| n.ch == WIDE_SPACER)
                        && cell_x + 2 * cw <= slot_right;
                    let fill_w = if is_wide { 2 * cw } else { cw };
                    let is_sel = p_grid.is_selected(row, col);

                    let mut match_kind: u8 = 0; // 1 = match, 2 = active match
                    for &(c0, c1, is_act) in &row_matches {
                        if col >= c0 && col < c1 {
                            match_kind = if is_act { 2 } else { 1 };
                            break;
                        }
                    }

                    let mut fg_col = resolve_color(
                        cell.fg,
                        palette,
                        true,
                        cell.flags.bold && term_cfg.bold_is_bright,
                    );
                    let mut bg_col = resolve_color(cell.bg, palette, false, false);
                    if cell.flags.inverse {
                        std::mem::swap(&mut fg_col, &mut bg_col);
                    }
                    if cell.flags.dim {
                        fg_col = fg_col.with_alpha(155);
                    }

                    // Cell background fill (skip default bg unless inverted/selected/match/cursor!)
                    let is_block_cursor =
                        is_cursor && pane_focused && effective_cursor_style == CursorStyle::Block;
                    if is_block_cursor {
                        canvas.fill_rect_fast(cell_x, cell_y, fill_w, ch, palette.cursor);
                        fg_col = palette.bg.with_alpha(255);
                    } else {
                        if bg_col != palette.bg || cell.flags.inverse {
                            canvas.fill_rect_fast(cell_x, cell_y, fill_w, ch, bg_col);
                        }
                        if match_kind == 2 {
                            canvas.fill_rect_fast(cell_x, cell_y, fill_w, ch, palette.accent);
                            fg_col = palette.bg.with_alpha(255);
                        } else if match_kind == 1 {
                            canvas.fill_rect_fast(
                                cell_x,
                                cell_y,
                                fill_w,
                                ch,
                                Color::rgba(229, 160, 67, 130),
                            );
                        }
                        if is_sel {
                            canvas.fill_rect_fast(cell_x, cell_y, fill_w, ch, palette.selection_bg);
                        }
                    }

                    if cell.ch != ' ' && cell.ch != '\0' {
                        if matches!(cell.ch, '\u{E0B0}' | '\u{E0B2}') {
                            draw_powerline_triangle(
                                canvas,
                                cell_x,
                                cell_y,
                                cw,
                                ch,
                                fg_col,
                                cell.ch == '\u{E0B0}',
                            );
                        } else {
                            let glyph_y_offset = self.atlas.glyph_y_offset;
                            let glyph = self.atlas.get_or_rasterize(
                                text,
                                cell.ch,
                                size_px,
                                cell.flags.bold,
                                cell.flags.italic,
                            );
                            if glyph.width > 0 && glyph.height > 0 {
                                canvas.blit_alpha_mask(
                                    &glyph.mask,
                                    glyph.width,
                                    glyph.height,
                                    cell_x + glyph.offset_x,
                                    cell_y + glyph.offset_y + glyph_y_offset,
                                    fg_col,
                                );
                            }
                        }
                    }

                    if cell.flags.underline {
                        let line_t = (1.0 * s).round().max(1.0) as i32;
                        canvas.fill_rect_fast(
                            cell_x,
                            cell_y + ch - line_t - 1,
                            fill_w,
                            line_t,
                            fg_col,
                        );
                    }
                    if cell.flags.strikethrough {
                        let line_t = (1.0 * s).round().max(1.0) as i32;
                        canvas.fill_rect_fast(cell_x, cell_y + ch / 2, fill_w, line_t, fg_col);
                    }

                    // Non-block focused cursor (Beam / Underline) and unfocused cursor indicator
                    if is_cursor && pane_focused {
                        let t = (2.0 * s).round().max(2.0) as i32;
                        match effective_cursor_style {
                            CursorStyle::Block => {}
                            CursorStyle::Beam => {
                                canvas.fill_rect_fast(cell_x, cell_y, t, ch, palette.cursor);
                            }
                            CursorStyle::Underline => {
                                canvas.fill_rect_fast(
                                    cell_x,
                                    cell_y + ch - t,
                                    cw,
                                    t,
                                    palette.cursor,
                                );
                            }
                        }
                    } else if is_cursor && !pane_focused {
                        let t = (1.0 * s).round().max(1.0) as i32;
                        canvas.fill_rect_fast(cell_x, cell_y, cw, t, palette.cursor);
                        canvas.fill_rect_fast(cell_x, cell_y + ch - t, cw, t, palette.cursor);
                        canvas.fill_rect_fast(cell_x, cell_y, t, ch, palette.cursor);
                        canvas.fill_rect_fast(cell_x + cw - t, cell_y, t, ch, palette.cursor);
                    }
                }
            }

            // 3. Interactive right-edge scrollbar per pane
            let sb_len = p_grid.scrollback.len();
            if sb_len > 0 && !p_grid.is_alt_screen() {
                let track_y = (rect.y + pad_y) as f32;
                let track_h = (rect.h - pad_y * 2).max(20) as f32;
                let bar_w = (5.0 * s).round().max(4.0);
                let bar_x = (slot_right as f32) - bar_w - (3.0 * s);
                let top_offset = sb_len.saturating_sub(p_grid.scroll_offset);
                if let Some(sb) = ScrollbarMetrics::compute(
                    bar_x,
                    track_y,
                    bar_w,
                    track_h,
                    sb_len + p_grid.rows,
                    p_grid.rows,
                    top_offset,
                    24.0 * s,
                ) {
                    let is_drag = dragging_scrollbar == Some(pane_layout.pane_id);
                    let is_hov = self.hovered_scrollbar == Some(pane_layout.pane_id);
                    sb.render(canvas, is_hov || p_grid.scroll_offset > 0, is_drag, theme);
                    self.pane_scrollbars.push((pane_layout.pane_id, sb));
                }
            }

            // Subtle inactive-pane veil when multiple split panes are visible
            if multi_pane && !is_active_pane {
                canvas.fill_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    Color::rgba(0, 0, 0, 34),
                );
            }
        }

        // 3b. Render split dividers (accent highlight on hover or active drag)
        for div in &self.divider_layouts {
            let highlighted = dragging_divider == Some(div.split_id)
                || self.hovered_divider == Some(div.split_id);
            let col = if highlighted {
                palette.accent
            } else {
                palette.border
            };
            canvas.fill_rect_fast(div.rect.x, div.rect.y, div.rect.w, div.rect.h, col);
        }

        // 4. Floating Scrollback Search Bar (Ctrl+Shift+F)
        if let Some(ref mut so) = search {
            let bar_w = (340.0 * s).min((w as f32) - 24.0 * s).max(180.0);
            let bar_h = 38.0 * s;
            let bar_x = (w as f32) - bar_w - 12.0 * s;
            let bar_y = tab_h as f32 + 8.0 * s;
            canvas.fill_rounded_rect(
                bar_x,
                bar_y,
                bar_w,
                bar_h,
                6.0 * s,
                palette.tabbar_bg.with_alpha(248),
            );
            canvas.stroke_rounded_rect(
                bar_x,
                bar_y,
                bar_w,
                bar_h,
                6.0 * s,
                (1.25 * s).max(1.5),
                palette.border,
            );

            let count_w = 56.0 * s;
            let inp_x = bar_x + 6.0 * s;
            let inp_y = bar_y + 4.0 * s;
            let inp_w = (bar_w - count_w - 14.0 * s).max(80.0 * s);
            let inp_h = bar_h - 8.0 * s;
            let placeholder = vexel_i18n::t("term.search_placeholder");
            let draw_res = so.input.render(
                canvas,
                text,
                inp_x,
                inp_y,
                inp_w,
                inp_h,
                s,
                theme,
                &placeholder,
                11.5 * s,
                None,
            );
            self.search_input_draw = Some(draw_res);

            let count_lbl = if so.matches.is_empty() {
                if so.input.is_empty() {
                    String::new()
                } else {
                    "0/0".to_string()
                }
            } else {
                format!("{}/{}", so.active_idx + 1, so.matches.len())
            };
            if !count_lbl.is_empty() {
                text.draw_text(
                    canvas,
                    &count_lbl,
                    (bar_x + bar_w - count_w - 6.0 * s).round() as i32,
                    bar_y.round() as i32,
                    count_w.round() as i32,
                    bar_h.round() as i32,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: 10.5 * s,
                        bold: true,
                        color: if so.matches.is_empty() {
                            palette.text_sec
                        } else {
                            palette.accent
                        },
                        align: TextAlign::Right,
                    },
                );
            }
        }

        // 5. Right-click Context Menu
        if let Some(menu) = context_menu {
            let items: Vec<(TermMenuAction, String, bool)> = vec![
                (
                    TermMenuAction::Copy,
                    vexel_i18n::t("ux.term_menu_copy"),
                    menu.has_selection,
                ),
                (
                    TermMenuAction::Paste,
                    vexel_i18n::t("ux.term_menu_paste"),
                    true,
                ),
                (
                    TermMenuAction::SplitH,
                    vexel_i18n::t("ux.term_menu_split_h"),
                    true,
                ),
                (
                    TermMenuAction::SplitV,
                    vexel_i18n::t("ux.term_menu_split_v"),
                    true,
                ),
                (
                    TermMenuAction::Search,
                    vexel_i18n::t("ux.term_menu_search"),
                    true,
                ),
                (
                    TermMenuAction::Settings,
                    vexel_i18n::t("ux.app_settings_menu"),
                    true,
                ),
                (
                    TermMenuAction::ClosePane,
                    vexel_i18n::t("ux.term_menu_close"),
                    true,
                ),
            ];
            let item_h = 28.0 * s;
            let pad = 5.0 * s;
            let menu_w = 186.0 * s;
            let menu_h = pad * 2.0 + item_h * items.len() as f32;
            let mx = ((menu.x as f32) * self.render_scale)
                .clamp(6.0 * s, (w as f32 - menu_w - 6.0 * s).max(6.0 * s));
            let my = ((menu.y as f32) * self.render_scale).clamp(
                tab_h as f32 + 4.0 * s,
                (h as f32 - menu_h - 6.0 * s).max(tab_h as f32 + 4.0 * s),
            );
            let mr = UiRect::new(mx, my, menu_w, menu_h);
            self.menu_rect = Some(mr);

            let rad = 7.0 * s;
            canvas.fill_rounded_rect(
                mx,
                my + 3.0 * s,
                menu_w,
                menu_h,
                rad,
                Color::rgba(0, 0, 0, 95),
            );
            canvas.fill_rounded_rect(
                mx,
                my,
                menu_w,
                menu_h,
                rad,
                palette.tabbar_bg.with_alpha(250),
            );
            canvas.stroke_rounded_rect(
                mx,
                my,
                menu_w,
                menu_h,
                rad,
                (1.0 * s).max(1.0),
                palette.border,
            );

            for (idx, (act, label, enabled)) in items.into_iter().enumerate() {
                let ry = my + pad + idx as f32 * item_h;
                let r = UiRect::new(mx + pad, ry, menu_w - pad * 2.0, item_h);
                let is_hov = enabled && self.hovered_menu == Some(act);
                if is_hov {
                    canvas.fill_rounded_rect(
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        4.0 * s,
                        palette.accent.with_alpha(55),
                    );
                }
                text.draw_text_ellipsized(
                    canvas,
                    &label,
                    (r.x + 10.0 * s).round() as i32,
                    r.y.round() as i32,
                    (r.w - 16.0 * s).round() as i32,
                    r.h.round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: 12.0 * s,
                        bold: false,
                        color: if !enabled {
                            palette.text_sec.with_alpha(110)
                        } else if act == TermMenuAction::ClosePane && is_hov {
                            Color::from_hex(&theme.colors.err).unwrap_or(palette.fg)
                        } else {
                            palette.fg
                        },
                        align: TextAlign::Left,
                    },
                );
                if enabled {
                    self.menu_hits.push((r, act));
                }
            }
        }

        // 6. Foreground Process Close Confirmation Modal
        if show_close_confirm {
            let title = vexel_i18n::t("ux.confirm_close_term_title");
            let msg = vexel_i18n::t("ux.confirm_close_term_msg");
            let confirm_lbl = vexel_i18n::t("ux.btn_close");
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
                &confirm_lbl,
                &cancel_lbl,
                true,
                self.hovered_confirm == Some(true),
                self.hovered_confirm == Some(false),
            );
            self.confirm_rects = Some(rects);
        }
    }
}

fn resolve_color(c: TermColor, palette: &TerminalPalette, is_fg: bool, bold_bright: bool) -> Color {
    match c {
        TermColor::DefaultFg => palette.fg,
        TermColor::DefaultBg => palette.bg,
        TermColor::Indexed(idx) => {
            if is_fg && bold_bright && idx < 8 {
                palette.resolve_indexed(idx + 8)
            } else {
                palette.resolve_indexed(idx)
            }
        }
        TermColor::Rgb(r, g, b) => Color::rgba(r, g, b, 255),
    }
}

/// Renders crisp, full-cell-height anti-aliased Powerline triangles (`U+E0B0` / `U+E0B2`)
/// so Agnoster/Powerline prompts have zero vertical seams at any font or line-height.
fn draw_powerline_triangle(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: Color,
    points_right: bool,
) {
    if w <= 0 || h <= 0 || color.a == 0 {
        return;
    }
    let mid = (h as f32) * 0.5;
    for dy in 0..h {
        let frac = (1.0 - ((dy as f32 + 0.5) - mid).abs() / mid).clamp(0.0, 1.0);
        let edge = frac * (w as f32);
        let full = (edge.floor() as i32).clamp(0, w);
        let rem = edge - full as f32;
        let py = y + dy;
        if points_right {
            if full > 0 {
                canvas.fill_rect_fast(x, py, full, 1, color);
            }
            if full < w && rem > 0.02 {
                let aa = ((color.a as f32) * rem).round().clamp(0.0, 255.0) as u8;
                canvas.blend_pixel(x + full, py, color.with_alpha(aa));
            }
        } else {
            if full > 0 {
                canvas.fill_rect_fast(x + w - full, py, full, 1, color);
            }
            if full < w && rem > 0.02 {
                let aa = ((color.a as f32) * rem).round().clamp(0.0, 255.0) as u8;
                canvas.blend_pixel(x + w - full - 1, py, color.with_alpha(aa));
            }
        }
    }
}
