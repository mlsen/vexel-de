//! Incremental repaint bookkeeping: which rows of a pane changed since the last painted frame,
//! how to reuse pixels when the content only scrolled, and which parts of each `wl_shm` buffer
//! are stale.
//!
//! A pane's text area is split into horizontal *bands*, one per drawn row. Band `b` holds row
//! `b`'s cells plus whatever glyph ink rows `b - 1` and `b + 1` spill into it (tall glyphs at
//! tight line heights), so a band is a pure function of three rows. The renderer compares
//! [`RowKey`]s of the previous and the current frame and repaints (or copies) only the bands
//! whose inputs changed.

use crate::grid::{Cell, TermColor};
use crate::renderer::Rect;

/// Everything that decides how one grid row is painted, given the frame-wide state
/// (font, palette, geometry, focus, selection) that the renderer keys separately.
#[derive(Debug, Clone)]
pub struct RowKey {
    /// `false` if the grid had no line for this row (nothing but background is painted).
    pub present: bool,
    /// The row's cells, including one cell past the last column (wide-char lookahead).
    pub cells: Vec<Cell>,
    /// Column of the cursor if it is visible in this row.
    pub cursor_col: Option<usize>,
    /// Selected columns `c0..=c1` of this row (selection is tied to screen positions).
    pub selection: Option<(usize, usize)>,
    pub hash: u64,
    /// Some glyph in this row inks above its cell (into the band above).
    pub overflow_up: bool,
    /// Some glyph in this row inks below its cell (into the band below).
    pub overflow_down: bool,
}

impl RowKey {
    pub fn new(
        present: bool,
        cells: &[Cell],
        cursor_col: Option<usize>,
        selection: Option<(usize, usize)>,
    ) -> Self {
        let mut h = RowHasher(present as u64);
        for c in cells {
            h.add(c.ch as u64 | (flag_bits(c) << 21) | (color_bits(c.fg) << 27));
            h.add(color_bits(c.bg));
        }
        h.add(cursor_col.map_or(u64::MAX, |c| c as u64));
        match selection {
            Some((a, b)) => {
                h.add(a as u64);
                h.add(b as u64);
            }
            None => h.add(u64::MAX - 1),
        }
        Self {
            present,
            cells: cells.to_vec(),
            cursor_col,
            selection,
            hash: h.0,
            overflow_up: false,
            overflow_down: false,
        }
    }

    /// Same painted content (exact comparison; the hash only short-circuits).
    pub fn same(&self, other: &RowKey) -> bool {
        self.hash == other.hash
            && self.present == other.present
            && self.cursor_col == other.cursor_col
            && self.selection == other.selection
            && self.cells == other.cells
    }
}

/// FxHash-style mixing: this runs over every visible cell each frame, so it must be far
/// cheaper than SipHash. Collisions only cost a missed scroll-copy; equality is exact.
struct RowHasher(u64);

impl RowHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

#[inline]
fn color_bits(c: TermColor) -> u64 {
    match c {
        TermColor::DefaultFg => 1 << 24,
        TermColor::DefaultBg => 2 << 24,
        TermColor::Indexed(i) => (3 << 24) | i as u64,
        TermColor::Rgb(r, g, b) => (4 << 24) | (r as u64) << 16 | (g as u64) << 8 | b as u64,
    }
}

#[inline]
fn flag_bits(c: &Cell) -> u64 {
    let f = c.flags;
    f.bold as u64
        | (f.dim as u64) << 1
        | (f.italic as u64) << 2
        | (f.underline as u64) << 3
        | (f.inverse as u64) << 4
        | (f.strikethrough as u64) << 5
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spill {
    Up,
    Down,
}

impl RowKey {
    fn spills(&self, dir: Spill) -> bool {
        match dir {
            Spill::Up => self.overflow_up,
            Spill::Down => self.overflow_down,
        }
    }
}

/// Does a neighbouring row contribute the same ink to the band in both frames?
fn neighbour_same(new: Option<&RowKey>, old: Option<&RowKey>, dir: Spill) -> bool {
    match (new, old) {
        (None, None) => true,
        (Some(n), Some(o)) => n.same(o) || (!n.spills(dir) && !o.spills(dir)),
        (Some(x), None) | (None, Some(x)) => !x.spills(dir),
    }
}

/// Would band `dst` of the new frame look exactly like band `src` of the old frame
/// (same geometry assumed)?
fn band_same(old: &[RowKey], new: &[RowKey], dst: usize, src: usize) -> bool {
    if !new[dst].same(&old[src]) {
        return false;
    }
    let above_new = dst.checked_sub(1).map(|i| &new[i]);
    let above_old = src.checked_sub(1).map(|i| &old[i]);
    let below_new = new.get(dst + 1);
    let below_old = old.get(src + 1);
    // The row above spills *down* into this band, the row below spills *up*.
    neighbour_same(above_new, above_old, Spill::Down)
        && neighbour_same(below_new, below_old, Spill::Up)
}

/// What to do with each band of a pane to turn the old frame into the new one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BandPlan {
    /// `(dst, src)` band copies, already in a safe in-place execution order.
    pub copies: Vec<(usize, usize)>,
    /// Bands to repaint from the grid, ascending.
    pub repaint: Vec<usize>,
    /// Detected content shift (`new[b] == old[b + shift]`), 0 if none was used.
    pub shift: isize,
}

impl BandPlan {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.copies.is_empty() && self.repaint.is_empty()
    }

    /// Every band whose pixels change (copied or repainted), ascending.
    pub fn touched(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .copies
            .iter()
            .map(|&(d, _)| d)
            .chain(self.repaint.iter().copied())
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// Plans the minimal band work. `old` and `new` must describe the same pane geometry
/// (same number of bands). Interior bands (all but the first and last, which also cover the
/// pane padding) may be satisfied by copying pixels from another band of the old frame when
/// the content scrolled.
pub fn plan_bands(old: &[RowKey], new: &[RowKey]) -> BandPlan {
    let n = new.len();
    debug_assert_eq!(old.len(), n);
    if old.len() != n {
        return BandPlan {
            repaint: (0..n).collect(),
            ..BandPlan::default()
        };
    }
    let unchanged: Vec<bool> = (0..n).map(|b| band_same(old, new, b, b)).collect();
    let changed = unchanged.iter().filter(|u| !**u).count();
    if changed <= 1 || n < 4 {
        return BandPlan {
            repaint: (0..n).filter(|&b| !unchanged[b]).collect(),
            ..BandPlan::default()
        };
    }

    // Scroll detection on row hashes: the shift that lines up the most interior rows.
    let interior = 1..n - 1;
    let mut best_shift = 0isize;
    let mut best_hits = n - changed;
    let max = (n - 2) as isize;
    for k in -max..=max {
        if k == 0 {
            continue;
        }
        let hits = interior
            .clone()
            .filter(|&b| {
                let s = b as isize + k;
                s >= 1 && (s as usize) < n - 1 && new[b].hash == old[s as usize].hash
            })
            .count();
        if hits > best_hits {
            best_hits = hits;
            best_shift = k;
        }
    }
    if best_shift == 0 {
        return BandPlan {
            repaint: (0..n).filter(|&b| !unchanged[b]).collect(),
            ..BandPlan::default()
        };
    }

    let mut plan = BandPlan {
        shift: best_shift,
        ..BandPlan::default()
    };
    for (b, &same) in unchanged.iter().enumerate() {
        if same {
            continue;
        }
        let s = b as isize + best_shift;
        let copyable = b >= 1
            && b < n - 1
            && s >= 1
            && (s as usize) < n - 1
            && band_same(old, new, b, s as usize);
        if copyable {
            plan.copies.push((b, s as usize));
        } else {
            plan.repaint.push(b);
        }
    }
    // Content moved up (shift > 0): destinations lie above their sources, so copying top-down
    // never overwrites a source that is still to be read. Moved down: bottom-up.
    if best_shift < 0 {
        plan.copies.reverse();
    }
    plan
}

/// Groups ascending band indices into inclusive runs of consecutive bands.
pub fn runs(bands: &[usize]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &b in bands {
        match out.last_mut() {
            Some((_, end)) if *end + 1 == b => *end = b,
            _ => out.push((b, b)),
        }
    }
    out
}

/// What changed on the canvas in one `render` call, in buffer pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameDamage {
    Full,
    Rects(Vec<Rect>),
}

impl FrameDamage {
    /// `true` if nothing on the canvas changed.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Rects(r) if r.is_empty())
    }

    /// Damaged pixel count for a `w`×`h` canvas.
    pub fn area(&self, w: i32, h: i32) -> u64 {
        match self {
            Self::Full => w as u64 * h as u64,
            Self::Rects(rs) => rs
                .iter()
                .map(|r| r.w.max(0) as u64 * r.h.max(0) as u64)
                .sum(),
        }
    }
}

/// Region of one `wl_shm` buffer that no longer matches the canvas. A buffer that sat out a
/// few frames (still held by the compositor) has missed all damage of those frames, so damage
/// accumulates per buffer until that buffer is written again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaleRegion {
    Full,
    Rects(Vec<Rect>),
}

/// Beyond this many rects the region collapses to its bounding box.
const MAX_STALE_RECTS: usize = 32;

impl Default for StaleRegion {
    fn default() -> Self {
        Self::Rects(Vec::new())
    }
}

impl StaleRegion {
    pub fn add(&mut self, damage: &FrameDamage) {
        match (&mut *self, damage) {
            (Self::Full, _) => {}
            (_, FrameDamage::Full) => *self = Self::Full,
            (Self::Rects(mine), FrameDamage::Rects(new)) => {
                for r in new {
                    if r.w > 0 && r.h > 0 && !mine.iter().any(|m| rect_contains(m, r)) {
                        mine.push(*r);
                    }
                }
                if mine.len() > MAX_STALE_RECTS {
                    let bb = bounding_box(mine);
                    mine.clear();
                    mine.push(bb);
                }
            }
        }
    }
}

fn rect_contains(outer: &Rect, inner: &Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h
}

fn bounding_box(rects: &[Rect]) -> Rect {
    let x0 = rects.iter().map(|r| r.x).min().unwrap_or(0);
    let y0 = rects.iter().map(|r| r.y).min().unwrap_or(0);
    let x1 = rects.iter().map(|r| r.x + r.w).max().unwrap_or(0);
    let y1 = rects.iter().map(|r| r.y + r.h).max().unwrap_or(0);
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> RowKey {
        let cells: Vec<Cell> = text
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        RowKey::new(true, &cells, None, None)
    }

    fn rows(lines: &[&str]) -> Vec<RowKey> {
        lines.iter().map(|l| row(l)).collect()
    }

    #[test]
    fn identical_frames_need_no_work() {
        let a = rows(&["a", "b", "c", "d", "e"]);
        let plan = plan_bands(&a, &a.clone());
        assert!(plan.is_empty());
    }

    #[test]
    fn single_changed_row_repaints_only_that_band() {
        let old = rows(&["a", "b", "12:00", "d", "e"]);
        let new = rows(&["a", "b", "12:01", "d", "e"]);
        let plan = plan_bands(&old, &new);
        assert_eq!(plan.repaint, vec![2]);
        assert!(plan.copies.is_empty());
    }

    #[test]
    fn cursor_move_repaints_old_and_new_cursor_rows() {
        let old = rows(&["a", "b", "c", "d", "e"]);
        let mut new = old.clone();
        new[1] = RowKey::new(true, &old[1].cells, Some(0), None);
        let mut old2 = old.clone();
        old2[3] = RowKey::new(true, &old[3].cells, Some(0), None);
        let plan = plan_bands(&old2, &new);
        assert_eq!(plan.repaint, vec![1, 3]);
    }

    #[test]
    fn spilling_glyphs_drag_in_neighbour_bands() {
        let old = rows(&["a", "b", "c", "d", "e"]);
        let mut new = old.clone();
        new[2] = row("Å");
        new[2].overflow_up = true;
        let plan = plan_bands(&old, &new);
        assert_eq!(plan.repaint, vec![1, 2]);

        // The old content spilling down also counts: its ink must be erased.
        let mut old = rows(&["a", "b", "g", "d", "e"]);
        old[2].overflow_down = true;
        let new = rows(&["a", "b", "x", "d", "e"]);
        assert_eq!(plan_bands(&old, &new).repaint, vec![2, 3]);
    }

    #[test]
    fn scroll_up_copies_interior_bands() {
        // tail -f: everything moves up one row, a new line appears at the bottom.
        let old = rows(&["l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7"]);
        let new = rows(&["l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8"]);
        let plan = plan_bands(&old, &new);
        assert_eq!(plan.shift, 1);
        // Band 0 and the last band have their own geometry (padding) and are repainted;
        // band 6 can't come from old band 7 (the last band) either.
        assert_eq!(plan.repaint, vec![0, 6, 7]);
        assert_eq!(plan.copies, vec![(1, 2), (2, 3), (3, 4), (4, 5), (5, 6)]);
        // Destinations above sources, executed top-down.
        assert!(plan.copies.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn scroll_down_copies_bottom_up() {
        let old = rows(&["l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8"]);
        let new = rows(&["l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7"]);
        let plan = plan_bands(&old, &new);
        assert_eq!(plan.shift, -1);
        assert!(plan.copies.windows(2).all(|w| w[0].0 > w[1].0));
        for &(dst, src) in &plan.copies {
            assert_eq!(src + 1, dst);
        }
    }

    #[test]
    fn copy_respects_neighbour_spill() {
        let old = rows(&["l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7"]);
        let mut new = rows(&["l1", "l2", "l3", "l4", "l5", "l6", "XX", "l8"]);
        // The new row 6 inks up into band 5, which the copied-from old band 6 never had.
        new[6].overflow_up = true;
        let plan = plan_bands(&old, &new);
        assert_eq!(plan.shift, 1);
        assert!(plan.repaint.contains(&5));
        assert!(plan.repaint.contains(&6));
        assert!(!plan.copies.iter().any(|&(d, _)| d == 5 || d == 6));
        assert!(plan.copies.contains(&(4, 5)));
    }

    #[test]
    fn executing_a_plan_reproduces_the_new_frame() {
        // Model each band's pixels as the content of its rows; run the plan on the old
        // "framebuffer" and compare with the new one.
        let old = rows(&["l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8", "l9"]);
        let new = rows(&["l3", "l4", "l5", "XX", "l7", "l8", "l9", "n1", "n2", "n3"]);
        let plan = plan_bands(&old, &new);
        assert_eq!(plan.shift, 3);
        let mut fb: Vec<String> = old
            .iter()
            .map(|r| r.cells.iter().map(|c| c.ch).collect())
            .collect();
        for &(dst, src) in &plan.copies {
            fb[dst] = fb[src].clone();
        }
        for &b in &plan.repaint {
            fb[b] = new[b].cells.iter().map(|c| c.ch).collect();
        }
        let want: Vec<String> = new
            .iter()
            .map(|r| r.cells.iter().map(|c| c.ch).collect())
            .collect();
        assert_eq!(fb, want);
        assert!(plan.copies.len() >= 4);
    }

    #[test]
    fn runs_merge_consecutive_bands() {
        assert_eq!(runs(&[0, 1, 2, 5, 7, 8]), vec![(0, 2), (5, 5), (7, 8)]);
        assert!(runs(&[]).is_empty());
    }

    #[test]
    fn stale_region_accumulates_until_written() {
        let r1 = Rect {
            x: 0,
            y: 10,
            w: 100,
            h: 20,
        };
        let r2 = Rect {
            x: 0,
            y: 50,
            w: 100,
            h: 20,
        };
        let mut stale = StaleRegion::default();
        stale.add(&FrameDamage::Rects(vec![r1]));
        stale.add(&FrameDamage::Rects(vec![r2]));
        stale.add(&FrameDamage::Rects(vec![r1]));
        assert_eq!(stale, StaleRegion::Rects(vec![r1, r2]));
        stale.add(&FrameDamage::Full);
        assert_eq!(stale, StaleRegion::Full);
        stale.add(&FrameDamage::Rects(vec![r1]));
        assert_eq!(stale, StaleRegion::Full);
    }

    #[test]
    fn stale_region_collapses_to_bounding_box() {
        let mut stale = StaleRegion::default();
        for i in 0..40 {
            stale.add(&FrameDamage::Rects(vec![Rect {
                x: 5,
                y: i * 10,
                w: 10,
                h: 5,
            }]));
        }
        let StaleRegion::Rects(rs) = &stale else {
            panic!("expected rects");
        };
        assert!(rs.len() <= MAX_STALE_RECTS);
        for i in 0..40 {
            let r = Rect {
                x: 5,
                y: i * 10,
                w: 10,
                h: 5,
            };
            assert!(rs.iter().any(|m| rect_contains(m, &r)), "lost {r:?}");
        }
    }
}
