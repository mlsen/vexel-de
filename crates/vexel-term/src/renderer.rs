use std::collections::HashMap;

use vexel_protocol::Theme;
use vexel_ui::{Canvas, Color, RasterizedGlyph, TextAlign, TextEngine, TextStyle};

use crate::grid::{GridPos, SearchMatch, TermColor, TerminalGrid};
use crate::palette::TerminalPalette;
use crate::split::{DividerLayout, PaneId, PaneLayout, PaneRect, SplitId, SplitNode};

pub const TABBAR_HEIGHT_LOGICAL: i32 = 30;
pub const GRID_PAD_X_LOGICAL: i32 = 10;
pub const GRID_PAD_Y_LOGICAL: i32 = 8;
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
}

pub struct GlyphAtlas {
    font_family: String,
    size_tenths: u32,
    pub cell_w: i32,
    pub cell_h: i32,
    cache: HashMap<(char, bool, bool), RasterizedGlyph>,
}

impl GlyphAtlas {
    pub fn new() -> Self {
        Self {
            font_family: String::new(),
            size_tenths: 0,
            cell_w: 14,
            cell_h: 28,
            cache: HashMap::with_capacity(256),
        }
    }

    pub fn ensure_metrics(&mut self, text: &mut TextEngine, font_family: &str, size_px: f32) {
        let tenths = (size_px * 10.0).round() as u32;
        if self.size_tenths == tenths && self.font_family == font_family {
            return;
        }
        self.font_family = font_family.to_string();
        self.size_tenths = tenths;
        self.cache.clear();

        let (cw, ch) = text.measure_mono_cell(Some(font_family), size_px);
        self.cell_w = cw.max(8);
        self.cell_h = ch.max(14);

        // Pre-warm common printable ASCII so first frame is instantaneous
        for code in 33u8..=126u8 {
            let ch = code as char;
            let g = text.rasterize_mono_glyph(ch, Some(font_family), size_px, false, false);
            self.cache.insert((ch, false, false), g);
        }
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
            let g = text.rasterize_mono_glyph(ch, Some(&self.font_family), size_px, bold, italic);
            self.cache.insert(key, g);
        }
        self.cache.get(&key).unwrap()
    }
}

pub struct SearchOverlay<'a> {
    pub query: &'a str,
    pub matches: &'a [SearchMatch],
    pub active_idx: usize,
}

pub struct TermRenderer {
    pub atlas: GlyphAtlas,
    pub tab_hits: Vec<(Rect, TabBarHit)>,
    pub hovered_tab: Option<TabBarHit>,
    pub hovered_divider: Option<SplitId>,
    pub render_scale: f32,
    pub pane_layouts: Vec<PaneLayout>,
    pub divider_layouts: Vec<DividerLayout>,
}

impl TermRenderer {
    pub fn new() -> Self {
        Self {
            atlas: GlyphAtlas::new(),
            tab_hits: Vec::new(),
            hovered_tab: None,
            hovered_divider: None,
            render_scale: 2.0,
            pane_layouts: Vec::new(),
            divider_layouts: Vec::new(),
        }
    }

    pub fn divider_px(buf_scale: f32) -> i32 {
        (SPLIT_DIVIDER_LOGICAL as f32 * buf_scale).round().max(2.0) as i32
    }

    pub fn content_bounds_phys(logical_w: u32, logical_h: u32, buf_scale: f32) -> PaneRect {
        let phys_w = (logical_w as f32 * buf_scale).round() as i32;
        let phys_h = (logical_h as f32 * buf_scale).round() as i32;
        let tab_h = (TABBAR_HEIGHT_LOGICAL as f32 * buf_scale).round() as i32;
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
        font_pt: f32,
        buf_scale: f32,
    ) {
        let size_px = (font_pt * buf_scale).clamp(14.0, 64.0);
        self.atlas
            .ensure_metrics(text, &theme.typography.mono_font, size_px);
    }

    pub fn compute_layout_for_tree(
        tree: &SplitNode,
        logical_w: u32,
        logical_h: u32,
        buf_scale: f32,
    ) -> (Vec<PaneLayout>, Vec<DividerLayout>) {
        let bounds = Self::content_bounds_phys(logical_w, logical_h, buf_scale);
        let div_px = Self::divider_px(buf_scale);
        let mut panes = Vec::new();
        let mut dividers = Vec::new();
        tree.layout(bounds, div_px, &mut panes, &mut dividers);
        (panes, dividers)
    }

    pub fn min_pane_size_phys(&self, buf_scale: f32) -> (i32, i32) {
        let pad_x = (GRID_PAD_X_LOGICAL as f32 * buf_scale).round() as i32;
        let pad_y = (GRID_PAD_Y_LOGICAL as f32 * buf_scale).round() as i32;
        let sb_reserve = (8.0 * buf_scale).round() as i32;
        let min_w = pad_x * 2 + sb_reserve + self.atlas.cell_w * 10;
        let min_h = pad_y * 2 + self.atlas.cell_h * 2;
        (min_w, min_h)
    }

    pub fn compute_grid_dims_for_rect(&self, rect: PaneRect, buf_scale: f32) -> (usize, usize) {
        let pad_x = (GRID_PAD_X_LOGICAL as f32 * buf_scale).round() as i32;
        let pad_y = (GRID_PAD_Y_LOGICAL as f32 * buf_scale).round() as i32;
        let sb_reserve = (8.0 * buf_scale).round() as i32;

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
        let pad_x = (GRID_PAD_X_LOGICAL as f32 * self.render_scale).round() as i32;
        let pad_y = (GRID_PAD_Y_LOGICAL as f32 * self.render_scale).round() as i32;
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

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        palette: &TerminalPalette,
        tab_titles: &[String],
        active_tab: usize,
        tree: &SplitNode,
        panes: &[(PaneId, &TerminalGrid)],
        active_pane: PaneId,
        dragging_divider: Option<SplitId>,
        search: Option<SearchOverlay<'_>>,
        font_pt: f32,
        window_focused: bool,
        buf_scale: f32,
    ) {
        self.tab_hits.clear();
        self.pane_layouts.clear();
        self.divider_layouts.clear();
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
        let s = buf_scale.clamp(1.0, 3.0);
        let size_px = (font_pt * s).clamp(14.0, 64.0);

        self.atlas
            .ensure_metrics(text, &theme.typography.mono_font, size_px);

        // Clear full terminal background
        canvas.clear(palette.bg);

        // 1. Sleek Top Tab Bar
        let tab_h = (TABBAR_HEIGHT_LOGICAL as f32 * s).round() as i32;
        canvas.fill_rect_fast(0, 0, w, tab_h, palette.tabbar_bg);
        canvas.fill_rect_fast(0, tab_h - (1.0 * s).round().max(1.0) as i32, w, (1.0 * s).round().max(1.0) as i32, palette.border);

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let tab_sz = (12.0 * s).clamp(11.0, 32.0);
        let meta_sz = (10.5 * s).clamp(10.0, 26.0);

        // Right-aligned live terminal telemetry pill ("110×32 · 12pt" or scrollback "↑ 42")
        let meta_txt = if grid.scroll_offset > 0 {
            format!("↑ {}  ·  {}×{}  ·  {:.0}pt", grid.scroll_offset, grid.cols, grid.rows, font_pt)
        } else {
            format!("{}×{}  ·  {:.0}pt", grid.cols, grid.rows, font_pt)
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
        let meta_w = (text.measure_width(&meta_txt, meta_style).ceil() as i32 + (16.0 * s) as i32).max(90);
        let meta_x = w - meta_w - (8.0 * s).round() as i32;
        if w > meta_w + (140.0 * s) as i32 {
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
            text.draw_text(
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
                    color: if is_active { palette.fg } else { palette.text_sec },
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
        let pad_x = (GRID_PAD_X_LOGICAL as f32 * s).round() as i32;
        let pad_y = (GRID_PAD_Y_LOGICAL as f32 * s).round() as i32;
        let content_bounds = PaneRect {
            x: 0,
            y: tab_h,
            w: w.max(1),
            h: (h - tab_h).max(1),
        };
        let div_px = Self::divider_px(s);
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
            let pane_search = if is_active_pane { search.as_ref() } else { None };

            for row in 0..p_grid.rows {
                let Some(line) = p_grid.visible_row(row) else {
                    continue;
                };
                let cell_y = oy + (row as i32) * ch;
                if cell_y + ch > slot_bottom {
                    break;
                }
                let abs_line = p_grid.abs_line_for_visible_row(row);

                for (col, &cell) in line.iter().enumerate().take(p_grid.cols) {
                    let cell_x = ox + (col as i32) * cw;
                    if cell_x + cw > slot_right {
                        break;
                    }

                    let is_cursor = cursor_vis && row == p_grid.cursor_row && col == p_grid.cursor_col;
                    let is_sel = p_grid.is_selected(row, col);

                    let mut match_kind: u8 = 0; // 1 = match, 2 = active match
                    if let Some(so) = pane_search {
                        for (mi, m) in so.matches.iter().enumerate() {
                            if m.abs_line == abs_line && col >= m.col_start && col < m.col_end {
                                match_kind = if mi == so.active_idx { 2 } else { 1 };
                                break;
                            }
                        }
                    }

                    let mut fg_col = resolve_color(cell.fg, palette, true, cell.flags.bold);
                    let mut bg_col = resolve_color(cell.bg, palette, false, false);
                    if cell.flags.inverse {
                        std::mem::swap(&mut fg_col, &mut bg_col);
                    }
                    if cell.flags.dim {
                        fg_col = fg_col.with_alpha(155);
                    }

                    // Cell background fill (skip default bg unless inverted/selected/match/cursor!)
                    if is_cursor && pane_focused {
                        canvas.fill_rect_fast(cell_x, cell_y, cw, ch, palette.cursor);
                        fg_col = palette.bg;
                    } else {
                        if bg_col != palette.bg || cell.flags.inverse {
                            canvas.fill_rect_fast(cell_x, cell_y, cw, ch, bg_col);
                        }
                        if match_kind == 2 {
                            canvas.fill_rect_fast(cell_x, cell_y, cw, ch, palette.accent);
                            fg_col = palette.bg;
                        } else if match_kind == 1 {
                            canvas.fill_rect_fast(cell_x, cell_y, cw, ch, Color::rgba(229, 160, 67, 130));
                        }
                        if is_sel {
                            canvas.fill_rect_fast(cell_x, cell_y, cw, ch, palette.selection_bg);
                        }
                    }

                    if cell.ch != ' ' && cell.ch != '\0' {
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
                                cell_y + glyph.offset_y,
                                fg_col,
                            );
                        }
                    }

                    if cell.flags.underline {
                        let line_t = (1.0 * s).round().max(1.0) as i32;
                        canvas.fill_rect_fast(cell_x, cell_y + ch - line_t - 1, cw, line_t, fg_col);
                    }
                    if cell.flags.strikethrough {
                        let line_t = (1.0 * s).round().max(1.0) as i32;
                        canvas.fill_rect_fast(cell_x, cell_y + ch / 2, cw, line_t, fg_col);
                    }

                    // Unfocused cursor: crisp hollow accent frame
                    if is_cursor && !pane_focused {
                        let t = (1.0 * s).round().max(1.0) as i32;
                        canvas.fill_rect_fast(cell_x, cell_y, cw, t, palette.cursor);
                        canvas.fill_rect_fast(cell_x, cell_y + ch - t, cw, t, palette.cursor);
                        canvas.fill_rect_fast(cell_x, cell_y, t, ch, palette.cursor);
                        canvas.fill_rect_fast(cell_x + cw - t, cell_y, t, ch, palette.cursor);
                    }
                }
            }

            // 3. Subtle right-edge scrollback indicator per pane
            let sb_len = p_grid.scrollback.len();
            if sb_len > 0 && !p_grid.is_alt_screen() {
                let track_y = rect.y + pad_y;
                let track_h = (rect.h - pad_y * 2).max(20);
                let total_lines = (sb_len + p_grid.rows) as f32;
                let thumb_h = ((p_grid.rows as f32 / total_lines) * track_h as f32)
                    .clamp(24.0 * s, track_h as f32);
                let pos_frac = 1.0 - (p_grid.scroll_offset as f32 / sb_len as f32).clamp(0.0, 1.0);
                let thumb_y = track_y as f32 + pos_frac * (track_h as f32 - thumb_h);
                let bar_w = (4.0 * s).round().max(3.0);
                let bar_x = (slot_right as f32) - bar_w - (3.0 * s);
                let col = if p_grid.scroll_offset > 0 {
                    palette.accent.with_alpha(190)
                } else {
                    palette.text_sec.with_alpha(70)
                };
                canvas.fill_rounded_rect(bar_x, thumb_y, bar_w, thumb_h, bar_w * 0.5, col);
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
        if let Some(so) = search {
            let bar_w = (310.0 * s).min((w as f32) - 24.0 * s).max(160.0);
            let bar_h = 32.0 * s;
            let bar_x = (w as f32) - bar_w - 12.0 * s;
            let bar_y = tab_h as f32 + 8.0 * s;
            canvas.fill_rounded_rect(bar_x, bar_y, bar_w, bar_h, 6.0 * s, palette.tabbar_bg.with_alpha(244));
            canvas.stroke_rounded_rect(bar_x, bar_y, bar_w, bar_h, 6.0 * s, (1.25 * s).max(1.5), palette.accent);

            let count_lbl = if so.matches.is_empty() {
                if so.query.is_empty() {
                    vexel_i18n::t("term.search_placeholder")
                } else {
                    "0/0".to_string()
                }
            } else {
                format!("{}/{}", so.active_idx + 1, so.matches.len())
            };
            let query_disp = format!("🔍 {}_", so.query);
            text.draw_text(
                canvas,
                &query_disp,
                (bar_x + 10.0 * s) as i32,
                bar_y as i32,
                (bar_w * 0.68) as i32,
                bar_h as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: 11.5 * s,
                    bold: false,
                    color: palette.fg,
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                &count_lbl,
                (bar_x + bar_w * 0.68) as i32,
                bar_y as i32,
                (bar_w * 0.30 - 6.0 * s) as i32,
                bar_h as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: 10.5 * s,
                    bold: true,
                    color: if so.matches.is_empty() { palette.text_sec } else { palette.accent },
                    align: TextAlign::Right,
                },
            );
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
