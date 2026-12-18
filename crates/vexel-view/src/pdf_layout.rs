//! Continuous vertical page layout: all pages stacked top to bottom, centred in the
//! viewport, in physical buffer pixels. Positions and sizes are whole pixels so a page bitmap rendered
//! at exactly that size blits 1:1 without resampling blur.

use std::ops::Range;

use crate::pdf::PageSize;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocLayout {
    pub rects: Vec<PageRect>,
    pub width: f64,
    pub height: f64,
    pub gap: f64,
}

impl DocLayout {
    /// `px_per_pt` maps PDF points to buffer pixels; `min_width` is the viewport width, so
    /// narrow documents are centred in it.
    pub fn compute(pages: &[PageSize], px_per_pt: f64, gap: f64, min_width: f64) -> Self {
        let size = |p: &PageSize| {
            (
                (p.w_pt * px_per_pt).round().max(1.0),
                (p.h_pt * px_per_pt).round().max(1.0),
            )
        };
        let widest = pages.iter().map(|p| size(p).0).fold(0.0, f64::max);
        let width = (widest + 2.0 * gap).max(min_width);
        let mut y = gap;
        let rects = pages
            .iter()
            .map(|p| {
                let (w, h) = size(p);
                // Centred in the viewport when it fits there, so one wide (landscape)
                // page does not push all portrait pages off-centre.
                let r = PageRect {
                    x: ((min_width - w) * 0.5).floor().max(gap),
                    y,
                    w,
                    h,
                };
                y += h + gap;
                r
            })
            .collect();
        Self {
            rects,
            width,
            height: y,
            gap,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Page at document y; a y in the gap below a page belongs to that page.
    pub fn page_at(&self, doc_y: f64) -> usize {
        let idx = self
            .rects
            .partition_point(|r| r.y + r.h + self.gap <= doc_y);
        idx.min(self.rects.len().saturating_sub(1))
    }

    /// `(page, fx, fy)`: the position as fractions of that page, which survives a zoom
    /// change (gaps do not scale with the zoom, page content does).
    pub fn anchor(&self, doc_x: f64, doc_y: f64) -> Option<(usize, f64, f64)> {
        let page = self.page_at(doc_y);
        let r = self.rects.get(page)?;
        Some((page, (doc_x - r.x) / r.w, (doc_y - r.y) / r.h))
    }

    pub fn point_for_anchor(&self, page: usize, fx: f64, fy: f64) -> Option<(f64, f64)> {
        let r = self.rects.get(page)?;
        Some((r.x + fx * r.w, r.y + fy * r.h))
    }

    /// Pages that intersect `[top, top + height)`.
    pub fn visible(&self, top: f64, height: f64) -> Range<usize> {
        let start = self.rects.partition_point(|r| r.y + r.h <= top);
        let end = self.rects.partition_point(|r| r.y < top + height);
        start..end.max(start)
    }

    /// The page covering most of the viewport (first one on ties).
    pub fn most_visible(&self, top: f64, height: f64) -> usize {
        let mut best = (self.page_at(top), 0.0);
        for i in self.visible(top, height) {
            let r = self.rects[i];
            let overlap = (r.y + r.h).min(top + height) - r.y.max(top);
            if overlap > best.1 + 0.5 {
                best = (i, overlap);
            }
        }
        best.0
    }

    /// Scroll range for a viewport; a document smaller than the viewport is centred
    /// (negative offset) instead of sticking to the top-left corner.
    pub fn scroll_range(&self, vp_extent: f64, horizontal: bool) -> (f64, f64) {
        let extent = if horizontal { self.width } else { self.height };
        if extent <= vp_extent {
            let c = ((extent - vp_extent) * 0.5).floor();
            (c, c)
        } else {
            (0.0, extent - vp_extent)
        }
    }
}

/// Points-to-pixel factor that makes `page` exactly as wide as the viewport minus margins.
pub fn fit_width_scale(page: PageSize, vp_w: f64, gap: f64) -> f64 {
    ((vp_w - 2.0 * gap) / page.w_pt).max(0.01)
}

/// Points-to-pixel factor that shows all of `page` inside the viewport.
pub fn fit_page_scale(page: PageSize, vp_w: f64, vp_h: f64, gap: f64) -> f64 {
    fit_width_scale(page, vp_w, gap).min(((vp_h - 2.0 * gap) / page.h_pt).max(0.01))
}

/// Render resolution for a page shown at `px_per_pt`, capped so one bitmap stays below
/// `max_pixels`.
pub fn render_dpi(page: PageSize, px_per_pt: f64, max_pixels: f64) -> f64 {
    let want = px_per_pt * 72.0;
    let cap = 72.0 * (max_pixels / (page.w_pt * page.h_pt)).sqrt();
    want.min(cap).max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: PageSize = PageSize {
        w_pt: 595.0,
        h_pt: 842.0,
    };
    const LANDSCAPE: PageSize = PageSize {
        w_pt: 842.0,
        h_pt: 595.0,
    };

    #[test]
    fn stacks_pages_with_gaps_and_centres_them() {
        let l = DocLayout::compute(&[A4, LANDSCAPE, A4], 1.0, 10.0, 1000.0);
        assert_eq!(l.width, 1000.0);
        assert_eq!(l.rects[0].y, 10.0);
        assert_eq!(l.rects[1].y, 10.0 + 842.0 + 10.0);
        assert_eq!(l.rects[2].y, l.rects[1].y + 595.0 + 10.0);
        assert_eq!(l.height, l.rects[2].y + 842.0 + 10.0);
        assert_eq!(l.rects[0].x, ((1000.0 - 595.0) * 0.5_f64).floor());
        assert_eq!(l.rects[1].x, 79.0);

        // Wider than the viewport: the widest page sets the document width.
        let wide = DocLayout::compute(&[A4, LANDSCAPE], 2.0, 10.0, 800.0);
        assert_eq!(wide.width, 1684.0 + 20.0);
        assert_eq!(wide.rects[1].x, 10.0);
        // A portrait page next to a landscape one stays centred in the viewport.
        let mixed = DocLayout::compute(&[A4, LANDSCAPE], 1.0, 10.0, 700.0);
        assert_eq!(mixed.width, 862.0);
        assert_eq!(mixed.rects[0].x, 52.0);
        assert_eq!(mixed.rects[1].x, 10.0);
    }

    #[test]
    fn finds_pages_by_position() {
        let l = DocLayout::compute(&[A4, A4, A4], 1.0, 10.0, 700.0);
        assert_eq!(l.page_at(0.0), 0);
        assert_eq!(l.page_at(855.0), 0); // gap below page 1
        assert_eq!(l.page_at(862.0), 1);
        assert_eq!(l.page_at(1e9), 2);
        assert_eq!(l.visible(0.0, 500.0), 0..1);
        assert_eq!(l.visible(800.0, 200.0), 0..2);
        assert_eq!(l.visible(l.height, 100.0), 3..3);
        // Page 2 fills most of a viewport that starts near the end of page 1.
        assert_eq!(l.most_visible(800.0, 700.0), 1);
        assert_eq!(l.most_visible(0.0, 700.0), 0);
    }

    #[test]
    fn anchor_survives_zoom() {
        let pages = [A4, LANDSCAPE, A4];
        let small = DocLayout::compute(&pages, 1.0, 10.0, 900.0);
        let (page, fx, fy) = small.anchor(450.0, 1000.0).unwrap();
        assert_eq!(page, 1);
        let big = DocLayout::compute(&pages, 2.0, 10.0, 900.0);
        let (x, y) = big.point_for_anchor(page, fx, fy).unwrap();
        let (p2, fx2, fy2) = big.anchor(x, y).unwrap();
        assert_eq!(p2, 1);
        assert!((fx - fx2).abs() < 1e-9 && (fy - fy2).abs() < 1e-9);
    }

    #[test]
    fn scroll_range_centres_small_documents() {
        let l = DocLayout::compute(&[A4], 0.5, 10.0, 600.0);
        let (lo, hi) = l.scroll_range(800.0, false);
        assert_eq!(lo, hi);
        assert!(lo < 0.0);
        let tall = DocLayout::compute(&[A4, A4], 1.0, 10.0, 600.0);
        assert_eq!(tall.scroll_range(800.0, false), (0.0, tall.height - 800.0));
        assert_eq!(tall.scroll_range(615.0, true), (0.0, 0.0));
        assert_eq!(tall.scroll_range(500.0, true), (0.0, 115.0));
    }

    #[test]
    fn fit_scales_and_render_cap() {
        let w = fit_width_scale(A4, 615.0, 10.0);
        assert!((w - 1.0).abs() < 1e-9);
        // Height is the limit for a portrait page in a landscape viewport.
        let p = fit_page_scale(A4, 2000.0, 862.0, 10.0);
        assert!((p - 1.0).abs() < 1e-9);
        assert_eq!(render_dpi(A4, 2.0, 1e12), 144.0);
        let capped = render_dpi(A4, 100.0, 1_000_000.0);
        let px = (A4.w_pt * capped / 72.0) * (A4.h_pt * capped / 72.0);
        assert!((px - 1_000_000.0).abs() < 1.0);
    }
}
