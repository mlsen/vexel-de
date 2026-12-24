use std::collections::HashMap;

use vexel_protocol::{CursorStyle, TerminalConfig, Theme};
use vexel_ui::{
    draw_confirm_modal, Canvas, Color, ModalFocus, RasterizedGlyph, ScrollbarHit, ScrollbarMetrics,
    TextAlign, TextEngine, TextInput, TextInputDrawResult, TextStyle, UiRect,
};

use crate::damage::{plan_bands, runs, BandPlan, FrameDamage, RowKey};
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
    /// The arrows beside the tabs when there are more than fit.
    ScrollLeft,
    ScrollRight,
}

/// Which tabs the tab bar shows, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TabStrip {
    /// First tab shown and how many are.
    first: usize,
    shown: usize,
    /// Left edge of the first tab, and the width of each.
    x: i32,
    tab_w: i32,
    /// Not all tabs fit: there is room for an arrow on both sides.
    overflow: bool,
}

/// Sizes the tab strip is laid out with, in pixels.
#[derive(Debug, Clone, Copy)]
struct TabStripMetrics {
    left: i32,
    right: i32,
    gap: i32,
    arrow_w: i32,
    min_tab_w: i32,
    max_tab_w: i32,
}

impl TabStrip {
    /// Fits `count` tabs between `left` and `right`, from tab `first` on if there are too
    /// many. `reveal` is a tab that has to be among those shown.
    fn new(count: usize, first: usize, reveal: Option<usize>, m: TabStripMetrics) -> Self {
        let fitting = |room: i32| ((room + m.gap) / (m.min_tab_w + m.gap)).max(1) as usize;
        let tab_w = |room: i32, n: usize| {
            let n = n.max(1) as i32;
            ((room - m.gap * (n - 1)) / n).clamp(1, m.max_tab_w)
        };
        let room = (m.right - m.left).max(1);
        if count <= fitting(room) {
            return Self {
                first: 0,
                shown: count,
                x: m.left,
                tab_w: tab_w(room, count),
                overflow: false,
            };
        }
        let arrow = m.arrow_w + m.gap;
        let room = (room - 2 * arrow).max(1);
        let shown = fitting(room);
        let mut first = first;
        if let Some(tab) = reveal {
            first = first.clamp((tab + 1).saturating_sub(shown), tab);
        }
        Self {
            first: first.min(count.saturating_sub(shown)),
            shown,
            x: m.left + arrow,
            tab_w: tab_w(room, shown),
            overflow: true,
        }
    }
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
        self.cell_w = cw.max(4);
        let scaled_h = ((ch as f32) * (lh as f32 / 100.0)).round() as i32;
        self.cell_h = scaled_h.max(8);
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

/// The font size in buffer pixels. The limits only guard against nonsense: every size that
/// can be set (8 to 24 pt) has to look different, at every display scale.
fn font_px(font_pt: f32, s: f32) -> f32 {
    (font_pt * s).clamp(8.0, 128.0)
}

/// What the tab bar says about a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabLabel {
    pub title: String,
    /// The bell rang there and nobody has looked yet.
    pub bell: bool,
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
    /// The tabs shown in the last frame.
    strip: Option<TabStrip>,
    /// First tab to show if not all fit.
    tab_first: usize,
    /// The user looks at other tabs than the active one, until another one becomes active.
    tabs_scrolled: bool,
    /// Active tab and number of tabs in the last frame.
    tabs_seen: (usize, usize),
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
    /// What the canvas shows, for incremental repaints.
    cache: Option<PaintCache>,
    pub last_stats: PaintStats,
}

impl TermRenderer {
    pub fn new() -> Self {
        Self {
            atlas: GlyphAtlas::new(),
            tab_hits: Vec::new(),
            hovered_tab: None,
            strip: None,
            tab_first: 0,
            tabs_scrolled: false,
            tabs_seen: (0, 0),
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
            cache: None,
            last_stats: PaintStats::default(),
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
        let size_px = font_px(font_pt, s);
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

    /// Is this on the tab bar, and are there more tabs than fit into it?
    pub fn over_scrollable_tabs(&self, logical_y: f64) -> bool {
        let tab_h = TABBAR_HEIGHT_LOGICAL as f32 * vexel_ui::ui_layout_scale(self.render_scale);
        logical_y * (self.render_scale as f64) < tab_h as f64
            && self.strip.is_some_and(|strip| strip.overflow)
    }

    /// Shows tabs further right (or left, if negative) in the tab bar. Returns whether that
    /// changed anything.
    pub fn scroll_tabs(&mut self, by: isize) -> bool {
        let Some(strip) = self.strip.as_mut().filter(|strip| strip.overflow) else {
            return false;
        };
        let last = self.tabs_seen.1.saturating_sub(strip.shown);
        let first = strip.first.saturating_add_signed(by).min(last);
        if first == strip.first {
            return false;
        }
        // The wheel may turn several steps before the next frame.
        strip.first = first;
        self.tab_first = first;
        self.tabs_scrolled = true;
        true
    }

    /// One click on an arrow: the next tabs, with one of the previous ones still in sight.
    pub fn tab_page(&self) -> isize {
        self.strip
            .map_or(1, |strip| strip.shown.saturating_sub(1).max(1) as isize)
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

    /// Forgets what was painted last; the next `render` repaints everything.
    pub fn invalidate(&mut self) {
        self.cache = None;
    }

    /// Paints the frame into `canvas`, which must still hold the previous frame. Only rows
    /// whose content changed are repainted when nothing frame-wide changed (size, scale, font,
    /// palette, layout, focus, hover, selection, scroll position, overlays); `force_full`
    /// requests a complete repaint (e.g. when the caller draws on top of the canvas itself).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        term_cfg: &TerminalConfig,
        palette: &TerminalPalette,
        tabs: &[TabLabel],
        active_tab: usize,
        tree: &SplitNode,
        panes: &[(PaneId, &TerminalGrid)],
        active_pane: PaneId,
        dragging_divider: Option<SplitId>,
        dragging_scrollbar: Option<PaneId>,
        search: Option<SearchOverlay<'_>>,
        context_menu: Option<TermContextMenu>,
        close_confirm: Option<ModalFocus>,
        font_pt: f32,
        active_profile: &str,
        window_focused: bool,
        buf_scale: f32,
        force_full: bool,
    ) -> FrameDamage {
        self.render_scale = buf_scale;
        self.pane_scrollbars.clear();

        let Some(&(_, grid)) = panes
            .iter()
            .find(|&&(id, _)| id == active_pane)
            .or_else(|| panes.first())
        else {
            self.cache = None;
            self.tab_hits.clear();
            self.pane_layouts.clear();
            self.divider_layouts.clear();
            self.search_input_draw = None;
            self.menu_rect = None;
            self.menu_hits.clear();
            self.confirm_rects = None;
            return FrameDamage::Full;
        };

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let size_px = font_px(font_pt, s);

        self.padding_logical = term_cfg.padding.clamp(0, 32);
        let mono_font = term_cfg
            .font_family
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .unwrap_or(&theme.typography.mono_font)
            .to_string();
        self.atlas
            .ensure_metrics(text, &mono_font, size_px, term_cfg.line_height);

        let tab_h = (TABBAR_HEIGHT_LOGICAL as f32 * s).round() as i32;
        self.pane_layouts.clear();
        self.divider_layouts.clear();
        let content_bounds = PaneRect {
            x: 0,
            y: tab_h,
            w: w.max(1),
            h: (h - tab_h).max(1),
        };
        tree.layout(
            content_bounds,
            Self::divider_px(buf_scale),
            &mut self.pane_layouts,
            &mut self.divider_layouts,
        );

        let overlay =
            force_full || search.is_some() || context_menu.is_some() || close_confirm.is_some();
        let frame_key = FrameKey {
            size: (w, h),
            scale_bits: buf_scale.to_bits(),
            font_pt_bits: font_pt.to_bits(),
            palette: palette.clone(),
            term_cfg: term_cfg.clone(),
            theme_bits: [
                theme.typography.ui_font.clone(),
                mono_font.clone(),
                theme.colors.border.clone(),
                theme.colors.accent.clone(),
                theme.colors.text_muted.clone(),
            ],
            active_tab,
            active_pane,
            window_focused,
            dragging_divider,
            dragging_scrollbar,
            hovered_divider: self.hovered_divider,
            hovered_scrollbar: self.hovered_scrollbar,
            panes: self.pane_layouts.clone(),
            dividers: self.divider_layouts.clone(),
            pane_state: self
                .pane_layouts
                .iter()
                .map(|pl| {
                    panes
                        .iter()
                        .find(|&&(id, _)| id == pl.pane_id)
                        .map(|&(_, g)| PaneStateKey::of(g))
                })
                .collect(),
            overlay,
        };
        if self.tabs_seen != (active_tab, tabs.len()) {
            self.tabs_seen = (active_tab, tabs.len());
            self.tabs_scrolled = false;
        }
        let tabbar_key = TabbarKey {
            first: self.tabs_scrolled.then_some(self.tab_first),
            tabs: tabs.to_vec(),
            active_tab,
            hovered_tab: self.hovered_tab,
            profile: active_profile.to_string(),
            meta: (grid.cols, grid.rows, grid.scroll_offset),
        };

        let ctx = FrameCtx {
            theme,
            term_cfg,
            palette,
            panes,
            active_pane,
            window_focused,
            dragging_scrollbar,
            size_px,
            s,
            w,
            h,
            tab_h,
        };

        if !overlay {
            if let Some(cache) = self.cache.take() {
                if cache.frame == frame_key {
                    let tabbar_changed = cache.tabbar != tabbar_key;
                    if let Some((damage, pane_caches)) = self.render_partial(
                        canvas,
                        text,
                        &ctx,
                        &cache,
                        tabbar_changed,
                        |r, c, t| {
                            r.draw_tabbar(
                                c,
                                t,
                                theme,
                                palette,
                                tabs,
                                active_tab,
                                grid,
                                font_pt,
                                active_profile,
                                &mono_font,
                                s,
                                w,
                                tab_h,
                            )
                        },
                    ) {
                        self.cache = Some(PaintCache {
                            frame: frame_key,
                            tabbar: tabbar_key,
                            panes: pane_caches,
                        });
                        return damage;
                    }
                }
            }
        }

        // Full repaint.
        self.search_input_draw = None;
        self.menu_rect = None;
        self.menu_hits.clear();
        self.confirm_rects = None;
        canvas.clear(palette.bg);
        self.draw_tabbar(
            canvas,
            text,
            theme,
            palette,
            tabs,
            active_tab,
            grid,
            font_pt,
            active_profile,
            &mono_font,
            s,
            w,
            tab_h,
        );
        let matches = search.as_ref().map(|so| (so.matches, so.active_idx));
        let pane_caches = self.paint_panes_full(canvas, text, &ctx, matches);
        self.draw_dividers_and_overlays(
            canvas,
            text,
            theme,
            palette,
            dragging_divider,
            search,
            context_menu,
            close_confirm,
            &mono_font,
            s,
            w,
            h,
            tab_h,
        );
        self.cache = Some(PaintCache {
            frame: frame_key,
            tabbar: tabbar_key,
            panes: pane_caches,
        });
        let area = w as u64 * h as u64;
        self.last_stats = PaintStats {
            full: true,
            rendered_px: area,
            copied_px: 0,
            damaged_px: area,
        };
        FrameDamage::Full
    }

    fn pane_geom(&self, rect: PaneRect, grid: &TerminalGrid, s: f32) -> PaneGeom {
        let pad_x = (self.padding_logical as f32 * s).round() as i32;
        let pad_y = ((self.padding_logical * 4 / 5) as f32 * s).round() as i32;
        let cw = self.atlas.cell_w;
        let ch = self.atlas.cell_h.max(1);
        let oy = rect.y + pad_y;
        // Rows are painted while they fit completely inside the pane.
        let fit = ((rect.bottom() - oy).max(0) / ch) as usize;
        let (bar_x, _) = scrollbar_x(rect, s);
        PaneGeom {
            rect,
            ox: rect.x + pad_x,
            oy,
            pad_y,
            strip_x: (bar_x.floor() as i32).clamp(rect.x, rect.right()),
            n: grid.rows.min(fit),
            cw,
            ch,
        }
    }

    fn row_style<'a>(
        ctx: &FrameCtx<'a>,
        grid: &TerminalGrid,
        pane_focused: bool,
        matches: Option<(&'a [SearchMatch], usize)>,
    ) -> RowStyle<'a> {
        RowStyle {
            palette: ctx.palette,
            bold_is_bright: ctx.term_cfg.bold_is_bright,
            cursor_vis: grid.cursor_visible && grid.scroll_offset == 0,
            pane_focused,
            cursor_style: match grid.cursor_shape_override {
                Some(1 | 2) => CursorStyle::Block,
                Some(3 | 4) => CursorStyle::Underline,
                Some(5 | 6) => CursorStyle::Beam,
                _ => ctx.term_cfg.cursor_style,
            },
            size_px: ctx.size_px,
            s: ctx.s,
            matches,
        }
    }

    /// Paints every pane completely onto a cleared canvas and returns what was painted.
    fn paint_panes_full(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        ctx: &FrameCtx<'_>,
        matches: Option<(&[SearchMatch], usize)>,
    ) -> Vec<PaneCache> {
        let layouts = self.pane_layouts.clone();
        let multi_pane = layouts.len() > 1;
        let mut caches = Vec::with_capacity(layouts.len());
        for pane_layout in &layouts {
            let Some(&(_, p_grid)) = ctx.panes.iter().find(|&&(id, _)| id == pane_layout.pane_id)
            else {
                caches.push(PaneCache::default());
                continue;
            };
            let rect = pane_layout.rect;
            let is_active_pane = pane_layout.pane_id == ctx.active_pane;
            let st = Self::row_style(
                ctx,
                p_grid,
                ctx.window_focused && is_active_pane,
                if is_active_pane { matches } else { None },
            );
            let geom = self.pane_geom(rect, p_grid, ctx.s);

            if multi_pane && is_active_pane {
                let bar_h = accent_bar_h(ctx.s);
                canvas.fill_rect_fast(rect.x, rect.y, rect.w, bar_h, ctx.palette.accent);
            }

            let mut rows = Vec::with_capacity(geom.n);
            for row in 0..geom.n {
                draw_row(
                    &mut self.atlas,
                    text,
                    canvas,
                    &st,
                    &geom,
                    p_grid,
                    row,
                    geom.row_clip(row),
                );
                let mut key = row_key(p_grid, row, st.cursor_vis);
                fill_overflow(&mut self.atlas, text, &mut key, p_grid, ctx.size_px);
                rows.push(key);
            }

            // Interactive right-edge scrollbar per pane
            let sb = pane_scrollbar(p_grid, rect, geom.pad_y, ctx.s);
            if let Some(sb) = sb {
                let is_drag = ctx.dragging_scrollbar == Some(pane_layout.pane_id);
                let is_hov = self.hovered_scrollbar == Some(pane_layout.pane_id);
                sb.render(
                    canvas,
                    is_hov || p_grid.scroll_offset > 0,
                    is_drag,
                    ctx.theme,
                );
                self.pane_scrollbars.push((pane_layout.pane_id, sb));
            }

            // Subtle inactive-pane veil when multiple split panes are visible
            if multi_pane && !is_active_pane {
                canvas.fill_rect_fast(rect.x, rect.y, rect.w, rect.h, INACTIVE_VEIL);
            }
            caches.push(PaneCache {
                rows,
                scrollbar: sb.map(|m| (m.track, m.thumb)),
            });
        }
        caches
    }

    /// Repaints only what changed since `cache` was painted. Returns `None` (having drawn
    /// nothing) when the frame can't be done incrementally.
    fn render_partial(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        ctx: &FrameCtx<'_>,
        cache: &PaintCache,
        tabbar_changed: bool,
        draw_tabbar: impl FnOnce(&mut Self, &mut Canvas, &mut TextEngine),
    ) -> Option<(FrameDamage, Vec<PaneCache>)> {
        let layouts = self.pane_layouts.clone();
        if cache.panes.len() != layouts.len() || ctx.w <= 0 || ctx.h <= 0 {
            return None;
        }
        let canvas_clip = Clip {
            x0: 0,
            y0: ctx.tab_h,
            x1: ctx.w,
            y1: ctx.h,
        };

        // Phase 1: plan every pane without drawing, so bailing out leaves the canvas intact.
        struct PanePlan<'g> {
            layout: PaneLayout,
            grid: &'g TerminalGrid,
            geom: PaneGeom,
            rows: Vec<RowKey>,
            plan: BandPlan,
            sb: Option<ScrollbarMetrics>,
            sb_changed: bool,
        }
        let mut plans: Vec<Option<PanePlan<'_>>> = Vec::with_capacity(layouts.len());
        for (i, pl) in layouts.iter().enumerate() {
            let Some(&(_, grid)) = ctx.panes.iter().find(|&&(id, _)| id == pl.pane_id) else {
                plans.push(None);
                continue;
            };
            let rect = pl.rect;
            let rect_clip = Clip::of(rect);
            if canvas_clip.intersect(rect_clip) != rect_clip {
                return None;
            }
            // Bands assume nothing else is painted over the pane.
            let overlaps_pane = layouts
                .iter()
                .enumerate()
                .any(|(j, o)| j != i && !rect_clip.intersect(Clip::of(o.rect)).is_empty());
            let overlaps_divider = self
                .divider_layouts
                .iter()
                .any(|d| !rect_clip.intersect(Clip::of(d.rect)).is_empty());
            if overlaps_pane || overlaps_divider {
                return None;
            }

            let geom = self.pane_geom(rect, grid, ctx.s);
            let old = &cache.panes[i];
            if old.rows.len() != geom.n {
                return None;
            }
            let cursor_vis = grid.cursor_visible && grid.scroll_offset == 0;
            let mut rows = Vec::with_capacity(geom.n);
            for (row, old_key) in old.rows.iter().enumerate() {
                let mut key = row_key(grid, row, cursor_vis);
                if key.same(old_key) {
                    key.overflow_up = old_key.overflow_up;
                    key.overflow_down = old_key.overflow_down;
                } else {
                    fill_overflow(&mut self.atlas, text, &mut key, grid, ctx.size_px);
                }
                rows.push(key);
            }
            let plan = plan_bands(&old.rows, &rows);

            let sb = pane_scrollbar(grid, rect, geom.pad_y, ctx.s);
            let sb_changed = sb.map(|m| (m.track, m.thumb)) != old.scrollbar;
            if sb_changed {
                if let Some(m) = sb {
                    // The scrollbar is anti-aliased and drawn unclipped: it must stay inside
                    // the strip that gets repainted for it.
                    let inside = m.track.x >= geom.strip_x as f32
                        && m.track.x + m.track.w <= rect.right() as f32
                        && m.track.y >= rect.y as f32
                        && m.track.y + m.track.h <= rect.bottom() as f32;
                    if !inside {
                        return None;
                    }
                }
            }
            plans.push(Some(PanePlan {
                layout: *pl,
                grid,
                geom,
                rows,
                plan,
                sb,
                sb_changed,
            }));
        }

        // Phase 2: execute.
        let mut damage: Vec<Rect> = Vec::new();
        let mut stats = PaintStats::default();
        if tabbar_changed {
            let bar = Clip {
                x0: 0,
                y0: 0,
                x1: ctx.w,
                y1: ctx.tab_h,
            };
            fill_exact(canvas, bar, premul_bytes(ctx.palette.bg));
            draw_tabbar(self, canvas, text);
            stats.rendered_px += bar.area();
            damage.push(bar.to_rect());
        }

        let bg = premul_bytes(ctx.palette.bg);
        let multi_pane = layouts.len() > 1;
        let mut caches = Vec::with_capacity(layouts.len());
        for pp in plans {
            let Some(pp) = pp else {
                caches.push(PaneCache::default());
                continue;
            };
            let geom = pp.geom;
            let is_active_pane = pp.layout.pane_id == ctx.active_pane;
            let st = Self::row_style(ctx, pp.grid, ctx.window_focused && is_active_pane, None);
            let deco = PaneDeco {
                multi_pane,
                is_active_pane,
                accent: ctx.palette.accent,
                accent_h: accent_bar_h(ctx.s),
            };

            for &(dst, src) in &pp.plan.copies {
                copy_band(canvas, &geom, dst, src);
                stats.copied_px += geom.band_clip(dst, dst).area();
            }
            for (a, b) in runs(&pp.plan.repaint) {
                let clip = geom.band_clip(a, b);
                fill_exact(canvas, clip, bg);
                deco.under(canvas, clip, geom.rect);
                let first = a.saturating_sub(1);
                let last = (b + 1).min(geom.n - 1);
                for row in first..=last {
                    let row_clip = clip.intersect(geom.row_clip(row));
                    draw_row(
                        &mut self.atlas,
                        text,
                        canvas,
                        &st,
                        &geom,
                        pp.grid,
                        row,
                        row_clip,
                    );
                }
                deco.over(canvas, clip, geom.rect);
                stats.rendered_px += clip.area();
            }
            for (a, b) in runs(&pp.plan.touched()) {
                damage.push(geom.band_clip(a, b).to_rect());
            }

            if pp.sb_changed {
                let clip = geom.strip_clip();
                fill_exact(canvas, clip, bg);
                deco.under(canvas, clip, geom.rect);
                if let Some(sb) = pp.sb {
                    let is_drag = ctx.dragging_scrollbar == Some(pp.layout.pane_id);
                    let is_hov = self.hovered_scrollbar == Some(pp.layout.pane_id);
                    sb.render(
                        canvas,
                        is_hov || pp.grid.scroll_offset > 0,
                        is_drag,
                        ctx.theme,
                    );
                }
                deco.over(canvas, clip, geom.rect);
                stats.rendered_px += clip.area();
                damage.push(clip.to_rect());
            }
            if let Some(sb) = pp.sb {
                self.pane_scrollbars.push((pp.layout.pane_id, sb));
            }
            caches.push(PaneCache {
                rows: pp.rows,
                scrollbar: pp.sb.map(|m| (m.track, m.thumb)),
            });
        }

        let damage = FrameDamage::Rects(damage);
        stats.damaged_px = damage.area(ctx.w, ctx.h);
        self.last_stats = stats;
        Some((damage, caches))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tabbar(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        palette: &TerminalPalette,
        tabs: &[TabLabel],
        active_tab: usize,
        grid: &TerminalGrid,
        font_pt: f32,
        active_profile: &str,
        mono_font: &str,
        s: f32,
        w: i32,
        tab_h: i32,
    ) {
        self.tab_hits.clear();
        let mono_font = mono_font.to_string();
        // 1. Sleek Top Tab Bar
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
        let show_meta = w > meta_w + gear_w + (150.0 * s) as i32;
        if show_meta {
            text.draw_text(canvas, &meta_txt, meta_x, 0, meta_w, tab_h, meta_style);
        }

        // Tabs + "+" New Tab button
        let tab_y = (3.0 * s).round() as i32;
        let item_h = (tab_h - (6.0 * s).round() as i32).max(16);
        let tab_gap = (4.0 * s).round() as i32;
        let plus_w = (26.0 * s).round() as i32;
        let arrow_w = (18.0 * s).round() as i32;
        let left = (6.0 * s).round() as i32;
        let tabs_end = if show_meta { meta_x } else { gear_rect.x };
        let strip = TabStrip::new(
            tabs.len(),
            self.tab_first,
            (!self.tabs_scrolled).then_some(active_tab),
            TabStripMetrics {
                left,
                right: tabs_end - plus_w - (12.0 * s).round() as i32,
                gap: tab_gap,
                arrow_w,
                min_tab_w: (96.0 * s).round() as i32,
                max_tab_w: (200.0 * s).round() as i32,
            },
        );
        self.tab_first = strip.first;
        self.strip = Some(strip);
        let tab_r = (4.0 * s).clamp(3.0, 8.0);

        let mut tx = strip.x;
        for (idx, tab) in tabs.iter().enumerate().skip(strip.first).take(strip.shown) {
            let rect = Rect {
                x: tx,
                y: tab_y,
                w: strip.tab_w,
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

            let mut lbl_x = rect.x + (9.0 * s).round() as i32;
            if tab.bell {
                let d = (6.0 * s).round();
                canvas.fill_rounded_rect(
                    lbl_x as f32,
                    rect.y as f32 + (rect.h as f32 - d) * 0.5,
                    d,
                    d,
                    d * 0.5,
                    Color::from_hex(&theme.colors.warn).unwrap_or(palette.accent),
                );
                lbl_x += (d + 6.0 * s).round() as i32;
            }
            let lbl_w = (close_rect.x - lbl_x - (4.0 * s).round() as i32).max(12);
            text.draw_text_ellipsized(
                canvas,
                &tab.title,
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
            tx += strip.tab_w + tab_gap;
        }

        if strip.overflow {
            let more_right = strip.first + strip.shown < tabs.len();
            for (x, label, hit, enabled) in [
                (left, "‹", TabBarHit::ScrollLeft, strip.first > 0),
                (tx, "›", TabBarHit::ScrollRight, more_right),
            ] {
                let rect = Rect {
                    x,
                    y: tab_y,
                    w: arrow_w,
                    h: item_h,
                };
                if enabled && self.hovered_tab == Some(hit) {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        tab_r,
                        palette.tab_hover_bg,
                    );
                }
                text.draw_text(
                    canvas,
                    label,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: tab_sz * 1.15,
                        bold: true,
                        color: if enabled {
                            palette.fg
                        } else {
                            palette.text_sec.with_alpha(90)
                        },
                        align: TextAlign::Center,
                    },
                );
                if enabled {
                    self.tab_hits.push((rect, hit));
                }
            }
            tx += arrow_w + tab_gap;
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
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_dividers_and_overlays(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        palette: &TerminalPalette,
        dragging_divider: Option<SplitId>,
        mut search: Option<SearchOverlay<'_>>,
        context_menu: Option<TermContextMenu>,
        close_confirm: Option<ModalFocus>,
        mono_font: &str,
        s: f32,
        w: i32,
        h: i32,
        tab_h: i32,
    ) {
        let ui_font = theme.typography.ui_font.clone();
        let mono_font = mono_font.to_string();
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
        if let Some(focus) = close_confirm {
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
            focus.draw(canvas, rects.0, rects.1, s, theme);
            self.confirm_rects = Some(rects);
        }
    }
}

/// Darkening veil over inactive split panes.
const INACTIVE_VEIL: Color = Color::rgba(0, 0, 0, 34);

/// Pixel statistics of the last `render` call (for tests and diagnostics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaintStats {
    pub full: bool,
    /// Pixels repainted from the grid / chrome.
    pub rendered_px: u64,
    /// Pixels moved within the canvas (scrolled content).
    pub copied_px: u64,
    /// Pixels reported as damaged to the compositor.
    pub damaged_px: u64,
}

/// Frame-wide inputs; any change forces a full repaint.
#[derive(Clone, PartialEq)]
struct FrameKey {
    size: (i32, i32),
    scale_bits: u32,
    font_pt_bits: u32,
    palette: TerminalPalette,
    term_cfg: TerminalConfig,
    theme_bits: [String; 5],
    active_tab: usize,
    active_pane: PaneId,
    window_focused: bool,
    dragging_divider: Option<SplitId>,
    dragging_scrollbar: Option<PaneId>,
    hovered_divider: Option<SplitId>,
    hovered_scrollbar: Option<PaneId>,
    panes: Vec<PaneLayout>,
    dividers: Vec<DividerLayout>,
    pane_state: Vec<Option<PaneStateKey>>,
    overlay: bool,
}

/// Per-pane state that shifts or recolours the whole grid.
#[derive(Clone, PartialEq)]
struct PaneStateKey {
    cols: usize,
    rows: usize,
    scroll_offset: usize,
    alt_screen: bool,
    selection: Option<(GridPos, GridPos)>,
    cursor_shape_override: Option<u8>,
}

impl PaneStateKey {
    fn of(grid: &TerminalGrid) -> Self {
        Self {
            cols: grid.cols,
            rows: grid.rows,
            scroll_offset: grid.scroll_offset,
            alt_screen: grid.is_alt_screen(),
            selection: grid.normalized_selection(),
            cursor_shape_override: grid.cursor_shape_override,
        }
    }
}

/// Everything the tab bar shows; a change repaints just the tab bar.
#[derive(Clone, PartialEq)]
struct TabbarKey {
    /// First tab shown, if the user scrolled there.
    first: Option<usize>,
    tabs: Vec<TabLabel>,
    active_tab: usize,
    hovered_tab: Option<TabBarHit>,
    profile: String,
    meta: (usize, usize, usize),
}

/// What the canvas currently shows.
struct PaintCache {
    frame: FrameKey,
    tabbar: TabbarKey,
    /// Parallel to `TermRenderer::pane_layouts`.
    panes: Vec<PaneCache>,
}

#[derive(Default)]
struct PaneCache {
    rows: Vec<RowKey>,
    scrollbar: Option<(UiRect, UiRect)>,
}

struct FrameCtx<'a> {
    theme: &'a Theme,
    term_cfg: &'a TerminalConfig,
    palette: &'a TerminalPalette,
    panes: &'a [(PaneId, &'a TerminalGrid)],
    active_pane: PaneId,
    window_focused: bool,
    dragging_scrollbar: Option<PaneId>,
    size_px: f32,
    s: f32,
    w: i32,
    h: i32,
    tab_h: i32,
}

struct RowStyle<'a> {
    palette: &'a TerminalPalette,
    bold_is_bright: bool,
    cursor_vis: bool,
    pane_focused: bool,
    cursor_style: CursorStyle,
    size_px: f32,
    s: f32,
    matches: Option<(&'a [SearchMatch], usize)>,
}

/// Half-open pixel rectangle `[x0, x1) × [y0, y1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Clip {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Clip {
    fn of(r: PaneRect) -> Self {
        Self {
            x0: r.x,
            y0: r.y,
            x1: r.right(),
            y1: r.bottom(),
        }
    }

    fn intersect(self, o: Clip) -> Clip {
        Clip {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    fn area(self) -> u64 {
        if self.is_empty() {
            0
        } else {
            (self.x1 - self.x0) as u64 * (self.y1 - self.y0) as u64
        }
    }

    fn to_rect(self) -> Rect {
        Rect {
            x: self.x0,
            y: self.y0,
            w: (self.x1 - self.x0).max(0),
            h: (self.y1 - self.y0).max(0),
        }
    }
}

/// Pixel geometry of one pane. The text area `[rect.x, strip_x)` is cut into one band per
/// painted row (the first and last band also cover the pane's top/bottom padding); the
/// scrollbar lives in the strip `[strip_x, rect.right())`. Bands and strip tile the pane.
#[derive(Debug, Clone, Copy)]
struct PaneGeom {
    rect: PaneRect,
    ox: i32,
    oy: i32,
    pad_y: i32,
    strip_x: i32,
    /// Number of painted rows (= bands).
    n: usize,
    cw: i32,
    ch: i32,
}

impl PaneGeom {
    fn band_top(&self, b: usize) -> i32 {
        if b == 0 {
            self.rect.y
        } else {
            self.oy + b as i32 * self.ch
        }
    }

    fn band_bottom(&self, b: usize) -> i32 {
        if b + 1 >= self.n {
            self.rect.bottom()
        } else {
            self.oy + (b as i32 + 1) * self.ch
        }
    }

    /// Bands `a..=b` of the text area.
    fn band_clip(&self, a: usize, b: usize) -> Clip {
        Clip {
            x0: self.rect.x,
            y0: self.band_top(a),
            x1: self.strip_x,
            y1: self.band_bottom(b),
        }
    }

    /// Where row `row` may paint: its own band and the two neighbouring ones (tall glyphs).
    fn row_clip(&self, row: usize) -> Clip {
        let last = self.n.saturating_sub(1);
        self.band_clip(row.saturating_sub(1), (row + 1).min(last))
    }

    fn strip_clip(&self) -> Clip {
        Clip {
            x0: self.strip_x,
            y0: self.rect.y,
            x1: self.rect.right(),
            y1: self.rect.bottom(),
        }
    }
}

/// Pane decorations painted below (accent bar) and above (inactive veil) the cells.
struct PaneDeco {
    multi_pane: bool,
    is_active_pane: bool,
    accent: Color,
    accent_h: i32,
}

impl PaneDeco {
    fn under(&self, canvas: &mut Canvas, clip: Clip, rect: PaneRect) {
        if self.multi_pane && self.is_active_pane {
            fill_clip(
                canvas,
                clip,
                rect.x,
                rect.y,
                rect.w,
                self.accent_h,
                self.accent,
            );
        }
    }

    fn over(&self, canvas: &mut Canvas, clip: Clip, rect: PaneRect) {
        if self.multi_pane && !self.is_active_pane {
            fill_clip(canvas, clip, rect.x, rect.y, rect.w, rect.h, INACTIVE_VEIL);
        }
    }
}

fn accent_bar_h(s: f32) -> i32 {
    (2.0 * s).round().max(2.0) as i32
}

/// Left edge and width of a pane's scrollbar.
fn scrollbar_x(rect: PaneRect, s: f32) -> (f32, f32) {
    let bar_w = (5.0 * s).round().max(4.0);
    (rect.right() as f32 - bar_w - 3.0 * s, bar_w)
}

fn pane_scrollbar(
    grid: &TerminalGrid,
    rect: PaneRect,
    pad_y: i32,
    s: f32,
) -> Option<ScrollbarMetrics> {
    let sb_len = grid.scrollback.len();
    if sb_len == 0 || grid.is_alt_screen() {
        return None;
    }
    let track_y = (rect.y + pad_y) as f32;
    let track_h = (rect.h - pad_y * 2).max(20) as f32;
    let (bar_x, bar_w) = scrollbar_x(rect, s);
    let top_offset = sb_len.saturating_sub(grid.scroll_offset);
    ScrollbarMetrics::compute(
        bar_x,
        track_y,
        bar_w,
        track_h,
        sb_len + grid.rows,
        grid.rows,
        top_offset,
        24.0 * s,
    )
}

fn row_key(grid: &TerminalGrid, row: usize, cursor_vis: bool) -> RowKey {
    match grid.visible_row(row) {
        Some(line) => {
            // One cell past the last column: the wide-glyph check peeks at it.
            let end = line.len().min(grid.cols + 1);
            let cursor = (cursor_vis && grid.cursor_row == row).then_some(grid.cursor_col);
            RowKey::new(true, &line[..end], cursor, row_selection(grid, row))
        }
        None => RowKey::new(false, &[], None, None),
    }
}

/// Columns of `row` that `TerminalGrid::is_selected` reports, as an inclusive range.
fn row_selection(grid: &TerminalGrid, row: usize) -> Option<(usize, usize)> {
    let (start, end) = grid.normalized_selection()?;
    // Selection rows are absolute lines; `row` is a row of the current view.
    let line = grid.abs_line_for_visible_row(row);
    if line < start.row || line > end.row {
        return None;
    }
    let c0 = if line == start.row { start.col } else { 0 };
    let c1 = if line == end.row { end.col } else { usize::MAX };
    Some((c0, c1))
}

/// Marks whether any glyph of the row inks outside its cell vertically.
fn fill_overflow(
    atlas: &mut GlyphAtlas,
    text: &mut TextEngine,
    key: &mut RowKey,
    grid: &TerminalGrid,
    size_px: f32,
) {
    let cell_h = atlas.cell_h;
    let y_off = atlas.glyph_y_offset;
    let (mut up, mut down) = (false, false);
    for cell in key.cells.iter().take(grid.cols) {
        if matches!(cell.ch, ' ' | '\0' | '\u{E0B0}' | '\u{E0B2}') {
            continue;
        }
        let glyph = grid.glyph(cell.ch);
        let g = atlas.get_or_rasterize(text, glyph, size_px, cell.flags.bold, cell.flags.italic);
        if g.width == 0 || g.height == 0 {
            continue;
        }
        let top = g.offset_y + y_off;
        up |= top < 0;
        down |= top + g.height as i32 > cell_h;
    }
    key.overflow_up = up;
    key.overflow_down = down;
}

/// `fill_rect_fast` restricted to `clip`.
fn fill_clip(canvas: &mut Canvas, clip: Clip, x: i32, y: i32, w: i32, h: i32, color: Color) {
    let r = clip.intersect(Clip {
        x0: x,
        y0: y,
        x1: x + w,
        y1: y + h,
    });
    if !r.is_empty() {
        canvas.fill_rect_fast(r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0, color);
    }
}

/// The premultiplied pixel `Canvas::clear(color)` writes.
fn premul_bytes(color: Color) -> [u8; 4] {
    let Some(mut px) = Canvas::new(1, 1) else {
        return [color.r, color.g, color.b, color.a];
    };
    px.clear(color);
    let b = px.as_rgba_bytes();
    [b[0], b[1], b[2], b[3]]
}

/// Overwrites `clip` with one premultiplied pixel value (a clipped `Canvas::clear`).
fn fill_exact(canvas: &mut Canvas, clip: Clip, px: [u8; 4]) {
    let w = canvas.width() as i32;
    let h = canvas.height() as i32;
    let c = clip.intersect(Clip {
        x0: 0,
        y0: 0,
        x1: w,
        y1: h,
    });
    if c.is_empty() {
        return;
    }
    let stride = w as usize * 4;
    let data = canvas.as_rgba_bytes_mut();
    for y in c.y0..c.y1 {
        let start = y as usize * stride + c.x0 as usize * 4;
        let end = y as usize * stride + c.x1 as usize * 4;
        for chunk in data[start..end].as_chunks_mut::<4>().0 {
            *chunk = px;
        }
    }
}

/// Moves the pixels of interior band `src` to interior band `dst` (same height).
fn copy_band(canvas: &mut Canvas, geom: &PaneGeom, dst: usize, src: usize) {
    let w = canvas.width() as i32;
    let h = canvas.height() as i32;
    let x0 = geom.rect.x.clamp(0, w) as usize;
    let x1 = geom.strip_x.clamp(0, w) as usize;
    let (sy, dy) = (geom.band_top(src), geom.band_top(dst));
    let rows = geom.band_bottom(src) - sy;
    if x1 <= x0 || rows != geom.band_bottom(dst) - dy || sy < 0 || dy < 0 {
        return;
    }
    if sy + rows > h || dy + rows > h {
        return;
    }
    let stride = w as usize * 4;
    let len = (x1 - x0) * 4;
    let data = canvas.as_rgba_bytes_mut();
    for i in 0..rows {
        let s_off = (sy + i) as usize * stride + x0 * 4;
        let d_off = (dy + i) as usize * stride + x0 * 4;
        data.copy_within(s_off..s_off + len, d_off);
    }
}

/// Paints one grid row, touching only pixels inside `clip`.
#[allow(clippy::too_many_arguments)]
fn draw_row(
    atlas: &mut GlyphAtlas,
    text: &mut TextEngine,
    canvas: &mut Canvas,
    st: &RowStyle<'_>,
    geom: &PaneGeom,
    grid: &TerminalGrid,
    row: usize,
    clip: Clip,
) {
    if clip.is_empty() {
        return;
    }
    let Some(line) = grid.visible_row(row) else {
        return;
    };
    let palette = st.palette;
    let s = st.s;
    let cw = geom.cw;
    let ch = geom.ch;
    let ox = geom.ox;
    let slot_right = geom.rect.right();
    let cell_y = geom.oy + (row as i32) * ch;

    // Pre-index search matches for this row (once instead of for every column)
    let mut row_matches: Vec<(usize, usize, bool)> = Vec::new();
    if let Some((matches, active_idx)) = st.matches {
        let abs_line = grid.abs_line_for_visible_row(row);
        // They are in the order of the text, and there may be very many.
        let first = matches.partition_point(|m| m.end_line < abs_line);
        for (mi, m) in matches.iter().enumerate().skip(first) {
            let Some(cols) = m.cols_in(abs_line) else {
                break;
            };
            row_matches.push((cols.start, cols.end, mi == active_idx));
        }
    }

    for (col, &cell) in line.iter().enumerate().take(grid.cols) {
        let cell_x = ox + (col as i32) * cw;
        if cell_x + cw > slot_right {
            break;
        }

        let is_cursor = st.cursor_vis && row == grid.cursor_row && col == grid.cursor_col;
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
        let is_sel = grid.is_selected(row, col);

        let mut match_kind: u8 = 0; // 1 = match, 2 = active match
        for &(c0, c1, is_act) in &row_matches {
            if col >= c0 && col < c1 {
                match_kind = if is_act { 2 } else { 1 };
                break;
            }
        }

        let mut fg_col =
            resolve_color(cell.fg, palette, true, cell.flags.bold && st.bold_is_bright);
        let mut bg_col = resolve_color(cell.bg, palette, false, false);
        if cell.flags.inverse {
            std::mem::swap(&mut fg_col, &mut bg_col);
        }
        if cell.flags.dim {
            fg_col = fg_col.with_alpha(155);
        }

        // Cell background fill (skip default bg unless inverted/selected/match/cursor!)
        let is_block_cursor = is_cursor && st.pane_focused && st.cursor_style == CursorStyle::Block;
        if is_block_cursor {
            fill_clip(canvas, clip, cell_x, cell_y, fill_w, ch, palette.cursor);
            fg_col = palette.bg.with_alpha(255);
        } else {
            if bg_col != palette.bg || cell.flags.inverse {
                fill_clip(canvas, clip, cell_x, cell_y, fill_w, ch, bg_col);
            }
            if match_kind == 2 {
                fill_clip(canvas, clip, cell_x, cell_y, fill_w, ch, palette.accent);
                fg_col = palette.bg.with_alpha(255);
            } else if match_kind == 1 {
                fill_clip(
                    canvas,
                    clip,
                    cell_x,
                    cell_y,
                    fill_w,
                    ch,
                    Color::rgba(229, 160, 67, 130),
                );
            }
            if is_sel {
                fill_clip(
                    canvas,
                    clip,
                    cell_x,
                    cell_y,
                    fill_w,
                    ch,
                    palette.selection_bg,
                );
            }
        }

        if cell.ch != ' ' && cell.ch != '\0' {
            if matches!(cell.ch, '\u{E0B0}' | '\u{E0B2}') {
                draw_powerline_triangle(
                    canvas,
                    clip,
                    cell_x,
                    cell_y,
                    cw,
                    ch,
                    fg_col,
                    cell.ch == '\u{E0B0}',
                );
            } else {
                let glyph_y_offset = atlas.glyph_y_offset;
                let glyph = atlas.get_or_rasterize(
                    text,
                    grid.glyph(cell.ch),
                    st.size_px,
                    cell.flags.bold,
                    cell.flags.italic,
                );
                if glyph.width > 0 && glyph.height > 0 {
                    canvas.blit_alpha_mask_clipped(
                        &glyph.mask,
                        glyph.width,
                        glyph.height,
                        cell_x + glyph.offset_x,
                        cell_y + glyph.offset_y + glyph_y_offset,
                        clip.x0,
                        clip.y0,
                        clip.x1,
                        clip.y1,
                        fg_col,
                    );
                }
            }
        }

        if cell.flags.underline {
            let line_t = (1.0 * s).round().max(1.0) as i32;
            fill_clip(
                canvas,
                clip,
                cell_x,
                cell_y + ch - line_t - 1,
                fill_w,
                line_t,
                fg_col,
            );
        }
        if cell.flags.strikethrough {
            let line_t = (1.0 * s).round().max(1.0) as i32;
            fill_clip(
                canvas,
                clip,
                cell_x,
                cell_y + ch / 2,
                fill_w,
                line_t,
                fg_col,
            );
        }

        // Non-block focused cursor (Beam / Underline) and unfocused cursor indicator
        if is_cursor && st.pane_focused {
            let t = (2.0 * s).round().max(2.0) as i32;
            match st.cursor_style {
                CursorStyle::Block => {}
                CursorStyle::Beam => {
                    fill_clip(canvas, clip, cell_x, cell_y, t, ch, palette.cursor);
                }
                CursorStyle::Underline => {
                    fill_clip(canvas, clip, cell_x, cell_y + ch - t, cw, t, palette.cursor);
                }
            }
        } else if is_cursor && !st.pane_focused {
            let t = (1.0 * s).round().max(1.0) as i32;
            fill_clip(canvas, clip, cell_x, cell_y, cw, t, palette.cursor);
            fill_clip(canvas, clip, cell_x, cell_y + ch - t, cw, t, palette.cursor);
            fill_clip(canvas, clip, cell_x, cell_y, t, ch, palette.cursor);
            fill_clip(canvas, clip, cell_x + cw - t, cell_y, t, ch, palette.cursor);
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
#[allow(clippy::too_many_arguments)]
fn draw_powerline_triangle(
    canvas: &mut Canvas,
    clip: Clip,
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
    let in_clip = |px: i32, py: i32| px >= clip.x0 && px < clip.x1 && py >= clip.y0 && py < clip.y1;
    let mid = (h as f32) * 0.5;
    for dy in 0..h {
        let py = y + dy;
        if py < clip.y0 || py >= clip.y1 {
            continue;
        }
        let frac = (1.0 - ((dy as f32 + 0.5) - mid).abs() / mid).clamp(0.0, 1.0);
        let edge = frac * (w as f32);
        let full = (edge.floor() as i32).clamp(0, w);
        let rem = edge - full as f32;
        if points_right {
            if full > 0 {
                fill_clip(canvas, clip, x, py, full, 1, color);
            }
            if full < w && rem > 0.02 && in_clip(x + full, py) {
                let aa = ((color.a as f32) * rem).round().clamp(0.0, 255.0) as u8;
                canvas.blend_pixel(x + full, py, color.with_alpha(aa));
            }
        } else {
            if full > 0 {
                fill_clip(canvas, clip, x + w - full, py, full, 1, color);
            }
            if full < w && rem > 0.02 && in_clip(x + w - full - 1, py) {
                let aa = ((color.a as f32) * rem).round().clamp(0.0, 255.0) as u8;
                canvas.blend_pixel(x + w - full - 1, py, color.with_alpha(aa));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split::SplitAxis;

    const W: u32 = 1200;
    const H: u32 = 760;

    fn tab_label(title: &str) -> TabLabel {
        TabLabel {
            title: title.to_string(),
            bell: false,
        }
    }

    struct Scene {
        text: TextEngine,
        theme: Theme,
        cfg: TerminalConfig,
        palette: TerminalPalette,
        scale: f32,
        font_pt: f32,
        titles: Vec<TabLabel>,
        active_tab: usize,
        focused: bool,
    }

    impl Scene {
        fn new(scale: f32, line_height: f32) -> Self {
            let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../themes/catppuccin-mocha.toml");
            let theme = Theme::from_file(theme_path).expect("load test theme");
            let cfg = TerminalConfig {
                line_height,
                ..TerminalConfig::default()
            };
            let palette = TerminalPalette::from_preset_or_theme(None, &theme, cfg.opacity);
            let font_pt = cfg.font_size;
            Self {
                text: TextEngine::new(),
                theme,
                cfg,
                palette,
                scale,
                font_pt,
                titles: vec![tab_label("shell")],
                active_tab: 0,
                focused: true,
            }
        }

        fn grid_for(&mut self, tree: &SplitNode, pane: PaneId) -> TerminalGrid {
            let mut r = TermRenderer::new();
            r.ensure_font_metrics(
                &mut self.text,
                &self.theme,
                &self.cfg,
                self.font_pt,
                self.scale,
            );
            let (panes, _) = TermRenderer::compute_layout_for_tree(tree, W, H, self.scale);
            let rect = panes.iter().find(|p| p.pane_id == pane).unwrap().rect;
            let (cols, rows) = r.compute_grid_dims_for_rect(rect, self.scale);
            TerminalGrid::new(cols, rows)
        }

        fn render(
            &mut self,
            r: &mut TermRenderer,
            canvas: &mut Canvas,
            tree: &SplitNode,
            grids: &[(PaneId, &TerminalGrid)],
            active: PaneId,
        ) -> FrameDamage {
            r.render(
                canvas,
                &mut self.text,
                &self.theme,
                &self.cfg,
                &self.palette,
                &self.titles,
                self.active_tab,
                tree,
                grids,
                active,
                None,
                None,
                None,
                None,
                None,
                self.font_pt,
                "Default",
                self.focused,
                self.scale,
                false,
            )
        }

        /// Renders incrementally into `canvas` and checks the result against a from-scratch
        /// repaint, and that every changed pixel lies inside the reported damage.
        fn step(
            &mut self,
            r: &mut TermRenderer,
            canvas: &mut Canvas,
            tree: &SplitNode,
            grids: &[(PaneId, &TerminalGrid)],
            active: PaneId,
        ) -> FrameDamage {
            let before = canvas.as_rgba_bytes().to_vec();
            let damage = self.render(r, canvas, tree, grids, active);

            let mut fresh = TermRenderer::new();
            let mut want = Canvas::new(W, H).unwrap();
            self.render(&mut fresh, &mut want, tree, grids, active);
            if let Some(i) = first_diff(canvas.as_rgba_bytes(), want.as_rgba_bytes()) {
                panic!(
                    "incremental frame differs from full repaint at ({}, {}); damage {damage:?}",
                    i % W as usize,
                    i / W as usize
                );
            }

            if let FrameDamage::Rects(rects) = &damage {
                let after = canvas.as_rgba_bytes();
                for (i, (a, b)) in before
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(after.as_chunks::<4>().0)
                    .enumerate()
                {
                    if a != b {
                        let (x, y) = ((i % W as usize) as f64, (i / W as usize) as f64);
                        assert!(
                            rects.iter().any(|r| r.contains(x, y)),
                            "pixel ({x}, {y}) changed outside damage {rects:?}"
                        );
                    }
                }
            }
            damage
        }
    }

    fn first_diff(a: &[u8], b: &[u8]) -> Option<usize> {
        a.as_chunks::<4>()
            .0
            .iter()
            .zip(b.as_chunks::<4>().0)
            .position(|(x, y)| x != y)
    }

    fn feed(grid: &mut TerminalGrid, data: &[u8]) {
        crate::grid::new_parser().advance(grid, data);
    }

    fn fill_screen(grid: &mut TerminalGrid) {
        for i in 0..grid.rows - 1 {
            feed(
                grid,
                format!(
                    "\x1b[3{}mline {i:03} \x1b[1mbold\x1b[0m Åg|jy 日本 \u{E0B0} {}\r\n",
                    i % 8,
                    "x".repeat(i % 30)
                )
                .as_bytes(),
            );
        }
        feed(grid, b"$ ");
    }

    fn band_count(d: &FrameDamage) -> usize {
        match d {
            FrameDamage::Full => usize::MAX,
            FrameDamage::Rects(r) => r.len(),
        }
    }

    /// Tabs that can be clicked, in order; checks that nothing in the tab bar overlaps.
    fn shown_tabs(r: &TermRenderer, w: u32) -> Vec<usize> {
        let mut tabs = Vec::new();
        let mut parts: Vec<Rect> = Vec::new();
        for &(rect, hit) in &r.tab_hits {
            assert!(
                rect.x >= 0 && rect.x + rect.w <= w as i32,
                "{hit:?}: {rect:?}"
            );
            match hit {
                TabBarHit::CloseTab(_) => continue, // inside its tab
                TabBarHit::SelectTab(i) => tabs.push(i),
                _ => {}
            }
            for o in &parts {
                let apart = rect.x + rect.w <= o.x || o.x + o.w <= rect.x;
                assert!(apart, "{hit:?} {rect:?} overlaps {o:?}");
            }
            parts.push(rect);
        }
        tabs
    }

    #[test]
    fn a_bell_marks_its_tab() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let grid = scene.grid_for(&tree, 1);
        let mut canvas = Canvas::new(W, H).unwrap();
        let mut r = TermRenderer::new();
        scene.titles.push(tab_label("build"));
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        scene.titles[1].bell = true;
        // Only the tab bar is painted again.
        let damage = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(band_count(&damage), 1);
        assert!(!r.last_stats.full);
    }

    #[test]
    fn every_font_size_looks_different() {
        for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
            let mut scene = Scene::new(scale, 1.0);
            let mut r = TermRenderer::new();
            let mut sizes = Vec::new();
            for pt in 8..=24 {
                r.ensure_font_metrics(&mut scene.text, &scene.theme, &scene.cfg, pt as f32, scale);
                sizes.push((r.atlas.size_tenths, r.atlas.cell_w, r.atlas.cell_h));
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
    fn the_active_tab_is_always_in_the_tab_bar() {
        for (scale, w) in [(1.0, 960), (1.0, 360), (1.0, 320), (2.0, 1200), (1.5, 800)] {
            let mut scene = Scene::new(scale, 1.0);
            let tree = SplitNode::leaf(1);
            let grid = scene.grid_for(&tree, 1);
            let mut canvas = Canvas::new(w, H).unwrap();
            let mut r = TermRenderer::new();
            scene.titles = (0..12).map(|i| tab_label(&format!("Shell {i}"))).collect();
            for active in [0, 11, 5, 6, 0, 3] {
                scene.active_tab = active;
                scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
                let tabs = shown_tabs(&r, w);
                assert!(tabs.contains(&active), "{active} not in {tabs:?} at {w}");
                assert!(r.tab_hits.iter().any(|(_, h)| *h == TabBarHit::NewTab));
            }
        }
    }

    #[test]
    fn all_tabs_can_be_reached_with_the_mouse() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let grid = scene.grid_for(&tree, 1);
        let mut canvas = Canvas::new(960, H).unwrap();
        let mut r = TermRenderer::new();
        scene.titles = (0..12).map(|i| tab_label(&format!("Shell {i}"))).collect();
        scene.active_tab = 11;
        scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert!(r.over_scrollable_tabs(5.0) && !r.over_scrollable_tabs(200.0));
        let has = |r: &TermRenderer, hit| r.tab_hits.iter().any(|(_, h)| *h == hit);
        assert!(has(&r, TabBarHit::ScrollLeft) && !has(&r, TabBarHit::ScrollRight));

        let mut seen: Vec<usize> = shown_tabs(&r, 960);
        while has(&r, TabBarHit::ScrollLeft) {
            assert!(r.scroll_tabs(-r.tab_page()));
            let damage = scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
            assert!(!damage.is_empty());
            seen.extend(shown_tabs(&r, 960));
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen, (0..12).collect::<Vec<_>>());
        assert!(!r.scroll_tabs(-1), "at the start already");
        // It stays there until another tab becomes active.
        scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(shown_tabs(&r, 960)[0], 0);
        scene.active_tab = 10;
        scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert!(shown_tabs(&r, 960).contains(&10));

        // Two steps of the wheel between two frames are two steps.
        let first = shown_tabs(&r, 960)[0];
        assert!(r.scroll_tabs(-1) && r.scroll_tabs(-1));
        scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(shown_tabs(&r, 960)[0], first - 2);

        // With few tabs there is nothing to scroll.
        scene.titles.truncate(3);
        scene.active_tab = 0;
        scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(shown_tabs(&r, 960), [0, 1, 2]);
        assert!(!r.over_scrollable_tabs(5.0) && !r.scroll_tabs(1));
    }

    #[test]
    fn single_line_update_repaints_only_that_row() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        // A status line clock in the middle of the screen (like tmux/htop do), cursor parked.
        feed(&mut grid, b"\x1b[?25l\x1b[10;1H12:00:00");
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        assert_eq!(
            scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1),
            FrameDamage::Full
        );
        let full = r.last_stats;
        let glyph = r
            .atlas
            .get_or_rasterize(&mut scene.text, 'l', 14.0, false, false);
        assert!(glyph.width > 0, "no monospace font available for the test");

        feed(&mut grid, b"\x1b[10;1H12:00:01");
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        let part = r.last_stats;
        assert!(!part.full);
        assert_eq!(band_count(&d), 1, "{d:?}");
        let FrameDamage::Rects(rects) = &d else {
            unreachable!()
        };
        assert!(rects[0].h <= r.atlas.cell_h * 3, "{rects:?}");
        eprintln!(
            "single-line update: full {} px, incremental rendered {} px, damaged {} px ({:.1}%)",
            full.rendered_px,
            part.rendered_px,
            part.damaged_px,
            100.0 * part.damaged_px as f64 / full.damaged_px as f64
        );
        assert!(part.damaged_px * 20 < full.damaged_px);

        // Nothing changed: no damage at all.
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn typing_and_cursor_moves_match_full_repaint() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        for chunk in [
            &b"l"[..],
            b"s -la",
            b"\x1b[5;7H",
            b"\x1b[7mINV\x1b[0m",
            b"\x1b[1;1H\x1b[2K",
            b"\x1b[20;3H\x1b[4munder\x1b[9mstrike\x1b[0m",
            "\x1b[12;40H😀日".as_bytes(),
            b"\x1b[38;2;255;0;0m\x1b[48;5;22mrgb\x1b[0m",
            b"\x1b[?25l",
            b"\x1b[?25h\x1b[3;3H",
        ] {
            feed(&mut grid, chunk);
            let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
            assert_ne!(d, FrameDamage::Full);
        }
    }

    #[test]
    fn scrolling_output_copies_rows_instead_of_repainting() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        let full = r.last_stats;
        for i in 0..6 {
            // `tail -f`: one or several new lines per frame at the bottom.
            for j in 0..=i % 3 {
                feed(&mut grid, format!("\r\nlog {i}.{j} Åg| entry").as_bytes());
            }
            scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
            let st = r.last_stats;
            assert!(!st.full);
            assert!(st.copied_px > 0, "{st:?}");
            assert!(st.rendered_px * 3 < full.rendered_px, "{st:?}");
        }
        eprintln!(
            "scroll by one line: full {} px rendered; incremental {} px rendered + {} px copied",
            full.rendered_px, r.last_stats.rendered_px, r.last_stats.copied_px
        );
    }

    #[test]
    fn scroll_regions_and_clears_match_full_repaint() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        for chunk in [
            // Scroll region rows 4..12, new lines at its bottom (vim/less style).
            &b"\x1b[4;12r\x1b[12;1H\nregion A\nregion B"[..],
            b"\x1b[4;1H\x1bMreverse",
            b"\x1b[r\x1b[2J\x1b[Hcleared",
            b"\x1b[?1049halt screen\x1b[10;10Hhi",
            b"\x1b[?1049l",
        ] {
            feed(&mut grid, chunk);
            scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        }
    }

    #[test]
    fn tight_line_height_glyph_overflow_matches_full_repaint() {
        let mut scene = Scene::new(1.0, 0.85);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        for chunk in [
            &b"\x1b[8;1H\x1b[2K"[..],
            "\x1b[8;1HÅÄÖ gjpqy ||| ÉÈ".as_bytes(),
            b"\x1b[9;1H\x1b[2K",
            b"\r\nscroll\r\nscroll",
        ] {
            feed(&mut grid, chunk);
            scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        }
    }

    #[test]
    fn split_panes_and_fractional_scale_match_full_repaint() {
        let mut scene = Scene::new(1.5, 1.0);
        let mut tree = SplitNode::leaf(1);
        assert!(tree.split_leaf(1, 2, 1, SplitAxis::SideBySide));
        let mut a = scene.grid_for(&tree, 1);
        let mut b = scene.grid_for(&tree, 2);
        fill_screen(&mut a);
        fill_screen(&mut b);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.step(&mut r, &mut canvas, &tree, &[(1, &a), (2, &b)], 1);
        for i in 0..4 {
            // Output in the inactive (veiled) pane and in the active one.
            feed(&mut b, format!("\r\nbg job {i}").as_bytes());
            feed(&mut a, format!("\x1b[2;2Htick {i}").as_bytes());
            let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &a), (2, &b)], 1);
            assert_ne!(d, FrameDamage::Full);
        }
    }

    #[test]
    fn selection_scrolls_with_the_output_incrementally() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        let a = grid.abs_pos(GridPos { row: 6, col: 3 });
        let b = grid.abs_pos(GridPos { row: 8, col: 12 });
        grid.selection = Some((a, b));
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        for i in 0..4 {
            // The highlighted text moves up with each new line; no full repaint needed,
            // and the result must equal a from-scratch frame (`step` checks that).
            feed(&mut grid, format!("\r\nnew line {i}").as_bytes());
            let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
            assert_ne!(d, FrameDamage::Full);
            assert!(grid.is_selected(6 - (i + 1), 5));
            assert!(!grid.is_selected(8, 5));
        }
    }

    #[test]
    fn frame_wide_changes_repaint_everything() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);

        grid.selection = Some((GridPos { row: 1, col: 2 }, GridPos { row: 3, col: 5 }));
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(d, FrameDamage::Full, "selection");

        feed(&mut grid, b"\r\nmore\r\nmore\r\nmore\r\nmore");
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        grid.scroll_view(3);
        assert_eq!(grid.scroll_offset, 3);
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(d, FrameDamage::Full, "scrollback view");
        grid.scroll_view(-3);
        scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);

        scene.focused = false;
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(d, FrameDamage::Full, "focus");

        scene.font_pt += 1.0;
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(d, FrameDamage::Full, "font size");

        scene.palette.bg = Color::rgba(1, 2, 3, 255);
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(d, FrameDamage::Full, "theme");

        // A title change only repaints the tab bar.
        scene.titles = vec![tab_label("vim")];
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        let FrameDamage::Rects(rects) = &d else {
            panic!("title change should be partial: {d:?}");
        };
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].y, 0);

        r.invalidate();
        let d = scene.step(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        assert_eq!(d, FrameDamage::Full, "invalidate");
    }

    /// Timing comparison; run with
    /// `cargo test -p vexel-term --release -- --ignored --nocapture paint_timing`.
    #[test]
    #[ignore]
    fn paint_timing() {
        let mut scene = Scene::new(1.0, 1.0);
        let tree = SplitNode::leaf(1);
        let mut grid = scene.grid_for(&tree, 1);
        fill_screen(&mut grid);
        let mut r = TermRenderer::new();
        let mut canvas = Canvas::new(W, H).unwrap();
        scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        let n = 200;

        let t = std::time::Instant::now();
        for i in 0..n {
            feed(
                &mut grid,
                format!("\x1b[10;1H12:00:{:02}", i % 60).as_bytes(),
            );
            r.invalidate();
            scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        }
        let full = t.elapsed() / n;

        let t = std::time::Instant::now();
        for i in 0..n {
            feed(
                &mut grid,
                format!("\x1b[10;1H12:01:{:02}", i % 60).as_bytes(),
            );
            scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        }
        let line = t.elapsed() / n;

        let rows = grid.rows;
        let t = std::time::Instant::now();
        for i in 0..n {
            feed(
                &mut grid,
                format!("\x1b[{rows};1H\r\nlog line {i}").as_bytes(),
            );
            scene.render(&mut r, &mut canvas, &tree, &[(1, &grid)], 1);
        }
        let scroll = t.elapsed() / n;
        eprintln!(
            "{W}x{H}, {}x{} cells: full repaint {full:?}, one-line update {line:?}, one-line scroll {scroll:?}",
            grid.cols, grid.rows
        );
    }
}
