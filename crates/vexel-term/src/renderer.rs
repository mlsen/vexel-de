use std::collections::HashMap;

use vexel_protocol::Theme;
use vexel_ui::{Canvas, Color, RasterizedGlyph, TextAlign, TextEngine, TextStyle};

use crate::grid::{GridPos, TermColor, TerminalGrid};
use crate::palette::TerminalPalette;

pub const TABBAR_HEIGHT_LOGICAL: i32 = 30;
pub const GRID_PAD_X_LOGICAL: i32 = 10;
pub const GRID_PAD_Y_LOGICAL: i32 = 8;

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

pub struct TermRenderer {
    pub atlas: GlyphAtlas,
    pub tab_hits: Vec<(Rect, TabBarHit)>,
    pub hovered_tab: Option<TabBarHit>,
    pub render_scale: f32,
    pub grid_origin_phys: (i32, i32),
}

impl TermRenderer {
    pub fn new() -> Self {
        Self {
            atlas: GlyphAtlas::new(),
            tab_hits: Vec::new(),
            hovered_tab: None,
            render_scale: 2.0,
            grid_origin_phys: (20, 76),
        }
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

    pub fn pixel_to_cell(
        &self,
        logical_x: f64,
        logical_y: f64,
        cols: usize,
        rows: usize,
    ) -> Option<GridPos> {
        let px = (logical_x * self.render_scale as f64).round() as i32;
        let py = (logical_y * self.render_scale as f64).round() as i32;
        let (ox, oy) = self.grid_origin_phys;
        if py < oy {
            return None;
        }
        let col = ((px - ox).max(0) / self.atlas.cell_w.max(1)) as usize;
        let row = ((py - oy).max(0) / self.atlas.cell_h.max(1)) as usize;
        Some(GridPos {
            row: row.min(rows.saturating_sub(1)),
            col: col.min(cols.saturating_sub(1)),
        })
    }

    pub fn compute_grid_dims(
        &mut self,
        text: &mut TextEngine,
        theme: &Theme,
        logical_w: u32,
        logical_h: u32,
        font_pt: f32,
        buf_scale: f32,
    ) -> (usize, usize) {
        let phys_w = (logical_w as f32 * buf_scale).round() as i32;
        let phys_h = (logical_h as f32 * buf_scale).round() as i32;
        let size_px = (font_pt * buf_scale).clamp(14.0, 64.0);
        self.atlas
            .ensure_metrics(text, &theme.typography.mono_font, size_px);

        let pad_x = (GRID_PAD_X_LOGICAL as f32 * buf_scale).round() as i32;
        let pad_y = (GRID_PAD_Y_LOGICAL as f32 * buf_scale).round() as i32;
        let tab_h = (TABBAR_HEIGHT_LOGICAL as f32 * buf_scale).round() as i32;
        let sb_reserve = (8.0 * buf_scale).round() as i32;

        let usable_w = (phys_w - pad_x * 2 - sb_reserve).max(self.atlas.cell_w * 10);
        let usable_h = (phys_h - tab_h - pad_y * 2).max(self.atlas.cell_h * 2);

        let cols = (usable_w / self.atlas.cell_w).max(10) as usize;
        let rows = (usable_h / self.atlas.cell_h).max(2) as usize;
        (cols, rows)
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
        grid: &TerminalGrid,
        font_pt: f32,
        window_focused: bool,
        buf_scale: f32,
    ) {
        self.tab_hits.clear();
        self.render_scale = buf_scale;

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

        // 2. Terminal Cell Grid
        let pad_x = (GRID_PAD_X_LOGICAL as f32 * s).round() as i32;
        let pad_y = (GRID_PAD_Y_LOGICAL as f32 * s).round() as i32;
        let ox = pad_x;
        let oy = tab_h + pad_y;
        self.grid_origin_phys = (ox, oy);

        let cw = self.atlas.cell_w;
        let ch = self.atlas.cell_h;
        let cursor_vis = grid.cursor_visible && grid.scroll_offset == 0;

        for row in 0..grid.rows {
            let Some(line) = grid.visible_row(row) else {
                continue;
            };
            let cell_y = oy + (row as i32) * ch;
            if cell_y >= h {
                break;
            }

            for col in 0..grid.cols.min(line.len()) {
                let cell = line[col];
                let cell_x = ox + (col as i32) * cw;
                if cell_x >= w {
                    break;
                }

                let is_cursor = cursor_vis && row == grid.cursor_row && col == grid.cursor_col;
                let is_sel = grid.is_selected(row, col);

                let mut fg_col = resolve_color(cell.fg, palette, true, cell.flags.bold);
                let mut bg_col = resolve_color(cell.bg, palette, false, false);
                if cell.flags.inverse {
                    std::mem::swap(&mut fg_col, &mut bg_col);
                }
                if cell.flags.dim {
                    fg_col = fg_col.with_alpha(155);
                }

                // Cell background fill (skip default bg unless inverted/selected/cursor!)
                if is_cursor && window_focused {
                    canvas.fill_rect_fast(cell_x, cell_y, cw, ch, palette.cursor);
                    fg_col = palette.bg;
                } else {
                    if bg_col != palette.bg || cell.flags.inverse {
                        canvas.fill_rect_fast(cell_x, cell_y, cw, ch, bg_col);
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
                if is_cursor && !window_focused {
                    let t = (1.0 * s).round().max(1.0) as i32;
                    canvas.fill_rect_fast(cell_x, cell_y, cw, t, palette.cursor);
                    canvas.fill_rect_fast(cell_x, cell_y + ch - t, cw, t, palette.cursor);
                    canvas.fill_rect_fast(cell_x, cell_y, t, ch, palette.cursor);
                    canvas.fill_rect_fast(cell_x + cw - t, cell_y, t, ch, palette.cursor);
                }
            }
        }

        // 3. Subtle right-edge scrollback indicator when scrollback is non-empty
        let sb_len = grid.scrollback.len();
        if sb_len > 0 && !grid.is_alt_screen() {
            let track_y = tab_h + pad_y;
            let track_h = (h - track_y - pad_y).max(20);
            let total_lines = (sb_len + grid.rows) as f32;
            let thumb_h = ((grid.rows as f32 / total_lines) * track_h as f32)
                .clamp(24.0 * s, track_h as f32);
            let pos_frac = 1.0 - (grid.scroll_offset as f32 / sb_len as f32).clamp(0.0, 1.0);
            let thumb_y = track_y as f32 + pos_frac * (track_h as f32 - thumb_h);
            let bar_w = (4.0 * s).round().max(3.0);
            let bar_x = (w as f32) - bar_w - (3.0 * s);
            let col = if grid.scroll_offset > 0 {
                palette.accent.with_alpha(190)
            } else {
                palette.text_sec.with_alpha(70)
            };
            canvas.fill_rounded_rect(bar_x, thumb_y, bar_w, thumb_h, bar_w * 0.5, col);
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
