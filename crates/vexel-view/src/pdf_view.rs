//! Document state of PDF mode: zoom, scroll position, page bitmap cache, thumbnails and
//! search. Independent of Wayland; `main.rs` feeds it window size and input.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use vexel_ui::TextInput;

use crate::pdf::{
    Bitmap, PdfEngine, PdfError, PdfEvent, PdfInfo, RenderJob, RenderKind, WakeFn,
    MAX_RENDER_PIXELS,
};
use crate::pdf_layout::{fit_page_scale, fit_width_scale, render_dpi, DocLayout};
use crate::pdf_text::{find_matches, PageText, SearchMatch};
use crate::pdf_ui::{chrome_rects, ChromeRects};

/// 100 % zoom = 96 logical pixels per inch, like browsers and most viewers.
const PT_TO_LOGICAL: f64 = 96.0 / 72.0;
pub const MIN_ZOOM: f64 = 0.1;
pub const MAX_ZOOM: f64 = 8.0;
/// Pages are re-rendered sharp once the zoom has not changed for this long.
const ZOOM_SETTLE: Duration = Duration::from_millis(180);
const PAGE_CACHE_BYTES: usize = 192 * 1024 * 1024;
const THUMB_CACHE_BYTES: usize = 32 * 1024 * 1024;
pub const THUMB_W_LOGICAL: f64 = 112.0;
const MAX_SEARCH_MATCHES: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    Width,
    Page,
    Free,
}

pub enum Load {
    Loading,
    Ready(PdfInfo),
    Failed(String),
}

pub enum TextLayer {
    Idle,
    Loading,
    Ready(Vec<PageText>),
    Failed(String),
}

pub struct Search {
    pub input: TextInput,
    pub matches: Vec<SearchMatch>,
    pub current: Option<usize>,
}

pub struct PdfView {
    pub path: PathBuf,
    engine: PdfEngine,
    pub load: Load,
    pub zoom: f64,
    pub fit: Fit,
    /// Viewport offset into the document layout, physical pixels.
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub layout: DocLayout,
    pub thumb_layout: DocLayout,
    pub rects: ChromeRects,
    win: (u32, u32),
    pub buf_scale: f64,
    pub pages: HashMap<usize, Bitmap>,
    pub thumbs: HashMap<usize, Bitmap>,
    pub page_errors: HashMap<usize, String>,
    thumb_errors: HashSet<usize>,
    settle_at: Option<Instant>,
    pub sidebar: bool,
    pub sidebar_scroll: f64,
    pub search: Option<Search>,
    pub text: TextLayer,
    last_jobs: Vec<RenderJob>,
    last_current: usize,
}

impl PdfView {
    pub fn open(path: PathBuf, wake: WakeFn) -> Self {
        let engine = PdfEngine::open(path.clone(), wake);
        Self {
            path,
            engine,
            load: Load::Loading,
            zoom: 1.0,
            fit: Fit::Width,
            scroll_x: 0.0,
            scroll_y: 0.0,
            layout: DocLayout::default(),
            thumb_layout: DocLayout::default(),
            rects: ChromeRects::default(),
            win: (0, 0),
            buf_scale: 1.0,
            pages: HashMap::new(),
            thumbs: HashMap::new(),
            page_errors: HashMap::new(),
            thumb_errors: HashSet::new(),
            settle_at: None,
            sidebar: false,
            sidebar_scroll: 0.0,
            search: None,
            text: TextLayer::Idle,
            last_jobs: Vec::new(),
            last_current: 0,
        }
    }

    pub fn info(&self) -> Option<&PdfInfo> {
        match &self.load {
            Load::Ready(info) => Some(info),
            _ => None,
        }
    }

    pub fn page_count(&self) -> usize {
        self.info().map_or(0, |i| i.pages.len())
    }

    fn vp_size(&self) -> (f64, f64) {
        (
            self.rects.viewport.w.max(1) as f64,
            self.rects.viewport.h.max(1) as f64,
        )
    }

    pub fn px_per_pt(&self) -> f64 {
        self.zoom * PT_TO_LOGICAL * self.buf_scale
    }

    fn gap(&self) -> f64 {
        (12.0 * self.buf_scale).round().max(4.0)
    }

    pub fn thumb_width_px(&self) -> f64 {
        (THUMB_W_LOGICAL * vexel_ui::ui_layout_scale(self.buf_scale as f32) as f64).round()
    }

    /// Updates window size / scale; relayouts (keeping the visible spot) when the viewport
    /// changed.
    pub fn sync_window(&mut self, phys_w: u32, phys_h: u32, buf_scale: f64) {
        let scale_changed = (buf_scale - self.buf_scale).abs() > 1e-9;
        self.win = (phys_w, phys_h);
        self.buf_scale = buf_scale;
        let old_vp = self.rects.viewport;
        self.refresh_rects();
        if scale_changed || old_vp != self.rects.viewport || self.layout.is_empty() {
            self.relayout_at(0.0, 0.0, true);
        }
    }

    fn refresh_rects(&mut self) {
        let s = vexel_ui::ui_layout_scale(self.buf_scale as f32);
        self.rects = chrome_rects(
            self.win.0 as i32,
            self.win.1 as i32,
            s,
            self.sidebar,
            self.search.is_some(),
        );
    }

    /// Re-applies the fit mode and recomputes the layout so the document point under the
    /// viewport position `(ax, ay)` stays where it is. With `keep_edges`, a view resting at
    /// the top/left edge stays there (used for resizes and panel toggles, not cursor zoom).
    fn relayout_at(&mut self, ax: f64, ay: f64, keep_edges: bool) {
        let Some(info) = self.info() else {
            return;
        };
        let pages = info.pages.clone();
        let anchor = self
            .layout
            .anchor(self.scroll_x + ax, self.scroll_y + ay)
            .filter(|_| !self.layout.is_empty());
        let (vw, vh) = self.vp_size();
        // Gaps do not scale with the zoom, so an anchor in the top/left margin would drift
        // by a few pixels; a view resting at the start stays there instead.
        let at_top = keep_edges
            && !self.layout.is_empty()
            && self.scroll_y <= self.layout.scroll_range(vh, false).0 + 0.5;
        let at_left = keep_edges && self.scroll_x <= self.layout.scroll_range(vw, true).0 + 0.5;
        let gap = self.gap();
        let cur = pages[self.current_page().min(pages.len() - 1)];
        let unit = PT_TO_LOGICAL * self.buf_scale;
        match self.fit {
            Fit::Width => self.zoom = fit_width_scale(cur, vw, gap) / unit,
            Fit::Page => self.zoom = fit_page_scale(cur, vw, vh, gap) / unit,
            Fit::Free => {}
        }
        self.zoom = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.layout = DocLayout::compute(&pages, self.px_per_pt(), gap, vw);
        let thumb_ppp = self.thumb_width_px() / pages.iter().map(|p| p.w_pt).fold(1.0, f64::max);
        let side_w = self.rects.sidebar.map_or(0.0, |r| r.w as f64);
        self.thumb_layout = DocLayout::compute(
            &pages,
            thumb_ppp,
            (26.0 * vexel_ui::ui_layout_scale(self.buf_scale as f32) as f64).round(),
            side_w,
        );
        if let Some((x, y)) = anchor.and_then(|(p, fx, fy)| self.layout.point_for_anchor(p, fx, fy))
        {
            self.scroll_x = x - ax;
            self.scroll_y = y - ay;
        }
        if at_top {
            self.scroll_y = f64::MIN;
        }
        if at_left {
            self.scroll_x = f64::MIN;
        }
        self.clamp_scroll();
    }

    pub fn clamp_scroll(&mut self) {
        let (vw, vh) = self.vp_size();
        let (x0, x1) = self.layout.scroll_range(vw, true);
        let (y0, y1) = self.layout.scroll_range(vh, false);
        // Not rounded here (drawing rounds): with fractional scales, rounding every step
        // would swallow part of each small drag or touchpad delta.
        self.scroll_x = self.scroll_x.clamp(x0, x1);
        self.scroll_y = self.scroll_y.clamp(y0, y1);
        self.follow_sidebar();
    }

    pub fn current_page(&self) -> usize {
        if self.layout.is_empty() {
            return 0;
        }
        self.layout.most_visible(self.scroll_y, self.vp_size().1)
    }

    fn follow_sidebar(&mut self) {
        let cur = self.current_page();
        if cur == self.last_current {
            return;
        }
        self.last_current = cur;
        self.reveal_thumb(cur);
    }

    fn reveal_thumb(&mut self, page: usize) {
        let Some(side) = self.rects.sidebar else {
            return;
        };
        let Some(r) = self.thumb_layout.rects.get(page) else {
            return;
        };
        let gap = self.thumb_layout.gap;
        let view_h = side.h as f64;
        if r.y - gap < self.sidebar_scroll {
            self.sidebar_scroll = r.y - gap;
        } else if r.y + r.h + gap > self.sidebar_scroll + view_h {
            self.sidebar_scroll = r.y + r.h + gap - view_h;
        }
        self.clamp_sidebar();
    }

    fn clamp_sidebar(&mut self) {
        let view_h = self.rects.sidebar.map_or(1.0, |r| r.h as f64);
        let max = (self.thumb_layout.height - view_h).max(0.0);
        self.sidebar_scroll = self.sidebar_scroll.clamp(0.0, max);
    }

    // ---------------------------------------------------------------- navigation

    pub fn scroll_by(&mut self, dx: f64, dy: f64) {
        self.scroll_x += dx;
        self.scroll_y += dy;
        self.clamp_scroll();
    }

    pub fn goto_page(&mut self, page: usize) {
        let Some(r) = self
            .layout
            .rects
            .get(page.min(self.page_count().saturating_sub(1)))
        else {
            return;
        };
        self.scroll_y = r.y - self.layout.gap;
        self.clamp_scroll();
    }

    /// Page whose top part is at the top edge of the viewport.
    fn top_page(&self) -> usize {
        self.layout.page_at(self.scroll_y + self.layout.gap)
    }

    pub fn next_page(&mut self) {
        let cur = self.top_page();
        self.goto_page(cur + 1);
    }

    pub fn prev_page(&mut self) {
        let top = self.top_page();
        let Some(r) = self.layout.rects.get(top) else {
            return;
        };
        // Partly scrolled into a page: go to its top first.
        if self.scroll_y > r.y - self.layout.gap + 1.0 {
            self.goto_page(top);
        } else {
            self.goto_page(top.saturating_sub(1));
        }
    }

    pub fn first_page(&mut self) {
        self.scroll_y = f64::MIN;
        self.clamp_scroll();
    }

    pub fn last_page(&mut self) {
        self.scroll_y = f64::MAX;
        self.clamp_scroll();
    }

    pub fn doc_wider_than_viewport(&self) -> bool {
        self.layout.width > self.vp_size().0 + 0.5
    }

    // ---------------------------------------------------------------- zoom

    /// Zooms by `factor` keeping the viewport point `(ax, ay)` fixed.
    pub fn zoom_at(&mut self, factor: f64, ax: f64, ay: f64) {
        let z = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (z - self.zoom).abs() < 1e-6 {
            return;
        }
        self.zoom = z;
        self.fit = Fit::Free;
        self.settle_at = Some(Instant::now() + ZOOM_SETTLE);
        self.relayout_at(ax, ay, false);
    }

    pub fn zoom_centered(&mut self, factor: f64) {
        let (vw, vh) = self.vp_size();
        self.zoom_at(factor, vw * 0.5, vh * 0.5);
    }

    pub fn set_zoom(&mut self, zoom: f64) {
        self.zoom_centered(zoom / self.zoom.max(1e-6));
    }

    pub fn set_fit(&mut self, fit: Fit) {
        let page = self.current_page();
        self.fit = fit;
        self.settle_at = Some(Instant::now() + ZOOM_SETTLE);
        let (vw, _) = self.vp_size();
        self.relayout_at(vw * 0.5, 0.0, true);
        if fit == Fit::Page {
            self.goto_page(page);
        }
    }

    // ---------------------------------------------------------------- panels

    pub fn toggle_sidebar(&mut self) {
        self.sidebar = !self.sidebar;
        self.refresh_rects();
        self.relayout_at(0.0, 0.0, true);
        let cur = self.current_page();
        self.last_current = cur;
        self.reveal_thumb(cur);
    }

    pub fn scroll_sidebar(&mut self, dy: f64) {
        self.sidebar_scroll += dy;
        self.clamp_sidebar();
    }

    /// Page under a point inside the sidebar (`y` relative to the sidebar top).
    pub fn thumb_at(&self, y: f64) -> Option<usize> {
        let doc_y = self.sidebar_scroll + y;
        let p = self.thumb_layout.page_at(doc_y);
        let r = self.thumb_layout.rects.get(p)?;
        (doc_y >= r.y - self.thumb_layout.gap * 0.5 && doc_y <= r.y + r.h + self.thumb_layout.gap)
            .then_some(p)
    }

    pub fn open_search(&mut self) {
        if let Some(search) = self.search.as_mut() {
            search.input.focused = true;
            search.input.select_all();
            return;
        }
        let mut input = TextInput::new();
        input.focused = true;
        self.search = Some(Search {
            input,
            matches: Vec::new(),
            current: None,
        });
        if matches!(self.text, TextLayer::Idle) && self.info().is_some() {
            self.text = TextLayer::Loading;
            self.engine.request_text();
        }
        self.refresh_rects();
        self.relayout_at(0.0, 0.0, true);
    }

    pub fn close_search(&mut self) {
        if self.search.take().is_some() {
            self.refresh_rects();
            self.relayout_at(0.0, 0.0, true);
        }
    }

    /// Re-runs the search after the query changed and jumps to the first match at or after
    /// the current page.
    pub fn search_changed(&mut self) {
        let cur = self.current_page();
        let TextLayer::Ready(text) = &self.text else {
            return;
        };
        let Some(search) = self.search.as_mut() else {
            return;
        };
        search.matches = find_matches(text, search.input.text(), MAX_SEARCH_MATCHES);
        search.current = if search.matches.is_empty() {
            None
        } else {
            Some(
                search
                    .matches
                    .iter()
                    .position(|m| m.page >= cur)
                    .unwrap_or(0),
            )
        };
        self.reveal_current_match();
    }

    pub fn search_step(&mut self, forward: bool) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        let n = search.matches.len();
        if n == 0 {
            return;
        }
        search.current = Some(match search.current {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => 0,
        });
        self.reveal_current_match();
    }

    fn reveal_current_match(&mut self) {
        let Some(m) = self
            .search
            .as_ref()
            .and_then(|s| s.current.and_then(|i| s.matches.get(i)))
        else {
            return;
        };
        let (Some(r), Some(size)) = (
            self.layout.rects.get(m.page),
            self.info().and_then(|i| i.pages.get(m.page)),
        ) else {
            return;
        };
        let k = r.w / size.w_pt;
        let (x0, y0, x1, y1) = m.rects.iter().fold(
            (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
            |(a, b, c, d), q| (a.min(q[0]), b.min(q[1]), c.max(q[2]), d.max(q[3])),
        );
        let (mx0, my0, mx1, my1) = (r.x + x0 * k, r.y + y0 * k, r.x + x1 * k, r.y + y1 * k);
        let (vw, vh) = self.vp_size();
        let margin = 48.0 * self.buf_scale;
        if my0 < self.scroll_y + margin || my1 > self.scroll_y + vh - margin {
            self.scroll_y = (my0 + my1) * 0.5 - vh * 0.5;
        }
        if mx0 < self.scroll_x || mx1 > self.scroll_x + vw {
            self.scroll_x = (mx0 + mx1) * 0.5 - vw * 0.5;
        }
        self.clamp_scroll();
    }

    // ---------------------------------------------------------------- worker glue

    /// Applies finished background work. Returns `true` when a redraw is needed.
    pub fn poll_events(&mut self) -> bool {
        let events = self.engine.drain();
        if events.is_empty() {
            return false;
        }
        for ev in events {
            match ev {
                PdfEvent::Info(Ok(info)) => {
                    self.load = Load::Ready(info);
                    self.layout = DocLayout::default();
                    self.relayout_at(0.0, 0.0, true);
                    self.first_page();
                    if self.search.is_some() && matches!(self.text, TextLayer::Idle) {
                        self.text = TextLayer::Loading;
                        self.engine.request_text();
                    }
                }
                PdfEvent::Info(Err(err)) => self.load = Load::Failed(err.message()),
                PdfEvent::Rendered { job, result } => match result {
                    Ok(bmp) => {
                        let map = match job.kind {
                            RenderKind::Page => &mut self.pages,
                            RenderKind::Thumb => &mut self.thumbs,
                        };
                        map.insert(job.page, bmp);
                        self.evict(job.kind);
                    }
                    Err(PdfError::MissingTool(tool)) => {
                        self.load = Load::Failed(PdfError::MissingTool(tool).message());
                    }
                    Err(err) if job.kind == RenderKind::Page => {
                        self.page_errors.insert(job.page, err.message());
                    }
                    Err(_) => {
                        self.thumb_errors.insert(job.page);
                    }
                },
                PdfEvent::Text(Ok(pages)) => {
                    self.text = TextLayer::Ready(pages);
                    self.search_changed();
                }
                PdfEvent::Text(Err(err)) => self.text = TextLayer::Failed(err.message()),
            }
        }
        true
    }

    /// Drops cached bitmaps farthest from the current page until the budget fits; pages on
    /// screen are never evicted.
    fn evict(&mut self, kind: RenderKind) {
        let (keep, budget, map) = match kind {
            RenderKind::Page => {
                let (_, vh) = self.vp_size();
                let vis = self.layout.visible(self.scroll_y, vh);
                // Keep the prefetched neighbours too, or they would be evicted and
                // re-requested in a loop when the budget is tight.
                (
                    vis.start.saturating_sub(1)..vis.end + 1,
                    PAGE_CACHE_BYTES,
                    &mut self.pages,
                )
            }
            RenderKind::Thumb => {
                let h = self.rects.sidebar.map_or(1.0, |r| r.h as f64);
                (
                    self.thumb_layout.visible(self.sidebar_scroll, h),
                    THUMB_CACHE_BYTES,
                    &mut self.thumbs,
                )
            }
        };
        let mut total: usize = map.values().map(|b| b.rgba.len()).sum();
        if total <= budget {
            return;
        }
        let centre = (keep.start + keep.end) / 2;
        let mut order: Vec<usize> = map.keys().copied().filter(|p| !keep.contains(p)).collect();
        order.sort_by_key(|p| std::cmp::Reverse(p.abs_diff(centre)));
        for p in order {
            if total <= budget {
                break;
            }
            if let Some(b) = map.remove(&p) {
                total -= b.rgba.len();
            }
        }
    }

    /// Next instant the view needs to wake up by itself (sharp re-render after zooming).
    pub fn next_deadline(&self) -> Option<Instant> {
        self.settle_at
    }

    /// Rebuilds the render queue for what is on screen: visible pages first (nearest to the
    /// current page first), then one page of prefetch on each side, then thumbnails.
    pub fn update_requests(&mut self, now: Instant) {
        if matches!(self.settle_at, Some(t) if now >= t) {
            self.settle_at = None;
        }
        let Some(info) = self.info() else {
            return;
        };
        let settling = self.settle_at.is_some();
        let n = info.pages.len();
        let (_, vh) = self.vp_size();
        let vis = self.layout.visible(self.scroll_y, vh);
        let cur = self.current_page();
        let mut order: Vec<usize> = vis.clone().collect();
        order.sort_by_key(|p| p.abs_diff(cur));
        if vis.start > 0 {
            order.push(vis.start - 1);
        }
        if vis.end < n {
            order.push(vis.end);
        }
        let ppp = self.px_per_pt();
        let mut jobs = Vec::with_capacity(order.len() + 8);
        for p in order {
            if self.page_errors.contains_key(&p) {
                continue;
            }
            let dpi = render_dpi(info.pages[p], ppp, MAX_RENDER_PIXELS);
            let fresh = match self.pages.get(&p) {
                Some(b) => settling || (b.dpi - dpi).abs() <= dpi * 0.01,
                None => false,
            };
            if !fresh {
                jobs.push(RenderJob {
                    page: p,
                    kind: RenderKind::Page,
                    dpi,
                });
            }
        }
        if let Some(side) = self.rects.sidebar {
            let thumb_ppp = self.thumb_layout.rects.first().zip(info.pages.first());
            if let Some((r, sz)) = thumb_ppp {
                let tppp = r.w / sz.w_pt;
                for p in self
                    .thumb_layout
                    .visible(self.sidebar_scroll, side.h as f64)
                {
                    if self.thumb_errors.contains(&p) {
                        continue;
                    }
                    let dpi = render_dpi(info.pages[p], tppp, MAX_RENDER_PIXELS);
                    let fresh = self
                        .thumbs
                        .get(&p)
                        .is_some_and(|b| (b.dpi - dpi).abs() <= dpi * 0.01);
                    if !fresh {
                        jobs.push(RenderJob {
                            page: p,
                            kind: RenderKind::Thumb,
                            dpi,
                        });
                    }
                }
            }
        }
        // Skip the lock when nothing changed (every input event ends up here).
        if jobs != self.last_jobs {
            self.engine.schedule(&jobs);
            self.last_jobs = jobs;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pdf::PageSize;

    const A4: PageSize = PageSize {
        w_pt: 595.0,
        h_pt: 842.0,
    };

    /// A view with a known document and no poppler involved (info injected directly).
    fn ready_view(pages: Vec<PageSize>) -> PdfView {
        let mut v = PdfView::open(
            PathBuf::from("/nonexistent/vexel-view-test.pdf"),
            Arc::new(|| {}),
        );
        v.load = Load::Ready(PdfInfo { pages });
        v.sync_window(1200, 900, 1.0);
        v
    }

    #[test]
    fn fit_width_and_page_navigation() {
        let mut v = ready_view(vec![A4; 5]);
        let vp = v.rects.viewport;
        let gap = v.layout.gap;
        assert_eq!(v.fit, Fit::Width);
        assert_eq!(v.layout.rects[0].w, vp.w as f64 - 2.0 * gap);
        assert_eq!(v.current_page(), 0);

        v.next_page();
        assert_eq!(v.current_page(), 1);
        assert_eq!(v.scroll_y, v.layout.rects[1].y - gap);
        // Partly into page 2: PgUp goes to its top first, then to page 1.
        v.scroll_by(0.0, 50.0);
        v.prev_page();
        assert_eq!(v.scroll_y, v.layout.rects[1].y - gap);
        v.prev_page();
        assert_eq!(v.scroll_y, 0.0);
        v.last_page();
        assert_eq!(v.current_page(), 4);
        assert_eq!(v.scroll_y, v.layout.height - vp.h as f64);
        v.first_page();
        assert_eq!(v.current_page(), 0);

        // The sidebar narrows the viewport; fit-width follows.
        v.toggle_sidebar();
        assert!(v.rects.viewport.w < vp.w);
        assert_eq!(v.layout.rects[0].w, v.rects.viewport.w as f64 - 2.0 * gap);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor_and_fit_page_fits() {
        let mut v = ready_view(vec![A4; 5]);
        v.goto_page(2);
        v.scroll_by(0.0, 120.0);
        let vp = v.rects.viewport;
        let (ax, ay) = (vp.w as f64 * 0.3, vp.h as f64 * 0.6);
        let before = v.layout.anchor(v.scroll_x + ax, v.scroll_y + ay).unwrap();
        v.zoom_at(1.5, ax, ay);
        assert_eq!(v.fit, Fit::Free);
        assert!(v.doc_wider_than_viewport());
        let after = v.layout.anchor(v.scroll_x + ax, v.scroll_y + ay).unwrap();
        assert_eq!(before.0, after.0);
        assert!((before.1 - after.1).abs() < 1e-3 && (before.2 - after.2).abs() < 1e-3);

        v.zoom_at(1000.0, ax, ay);
        assert_eq!(v.zoom, MAX_ZOOM);

        v.set_fit(Fit::Page);
        let page = v.current_page();
        let r = v.layout.rects[page];
        assert!(r.h <= v.rects.viewport.h as f64);
        assert!(r.y >= v.scroll_y && r.y + r.h <= v.scroll_y + v.rects.viewport.h as f64);
    }
}
