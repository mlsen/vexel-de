//! Which tabs the tab bar shows, and where, when there may be more than fit.

/// Sizes the tab bar is laid out with, in pixels.
#[derive(Debug, Clone, Copy)]
pub struct TabMetrics {
    pub left: f32,
    /// Right end of the tabs and of the "+" button behind them.
    pub right: f32,
    pub gap: f32,
    pub arrow_w: f32,
    pub plus_w: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabStrip {
    /// First tab shown.
    pub first: usize,
    /// Left edge and width of the tabs shown.
    pub tabs: Vec<(f32, f32)>,
    /// Not all tabs fit: the left edges of the arrows on both sides.
    pub arrows: Option<(f32, f32)>,
    /// Left edge of the "+" button.
    pub plus_x: f32,
    /// The first tab when scrolled to the right end.
    last_first: usize,
}

impl TabStrip {
    /// Lays out tabs of the given widths, from tab `first` on if there are too many.
    /// `reveal` is a tab that has to be among those shown.
    pub fn new(widths: &[f32], first: usize, reveal: Option<usize>, m: TabMetrics) -> Self {
        let place = |tabs: &[f32], mut x: f32, room: f32| {
            let mut placed = Vec::with_capacity(tabs.len());
            for w in tabs {
                let w = w.min((room - m.gap).max(1.0));
                placed.push((x, w));
                x += w + m.gap;
            }
            (placed, x)
        };
        let room = (m.right - m.left - m.plus_w).max(1.0);
        if widths.iter().map(|w| w + m.gap).sum::<f32>() <= room {
            let (tabs, plus_x) = place(widths, m.left, room);
            return Self {
                first: 0,
                tabs,
                arrows: None,
                plus_x,
                last_first: 0,
            };
        }

        let room = (room - 2.0 * (m.arrow_w + m.gap)).max(1.0);
        // How many tabs fit, one after the other; one is always shown.
        let fitting = |tabs: &mut dyn Iterator<Item = &f32>| {
            let mut used = 0.0;
            tabs.take_while(|w| {
                used += **w + m.gap;
                used <= room
            })
            .count()
            .max(1)
        };
        let last_first = widths.len() - fitting(&mut widths.iter().rev());
        let mut first = first.min(last_first);
        if let Some(tab) = reveal.filter(|&tab| tab < widths.len()) {
            let earliest = tab + 1 - fitting(&mut widths[..=tab].iter().rev());
            first = first.clamp(earliest, tab);
        }
        let shown = fitting(&mut widths[first..].iter());
        let arrow = m.arrow_w + m.gap;
        let (tabs, end) = place(&widths[first..first + shown], m.left + arrow, room);
        Self {
            first,
            tabs,
            arrows: Some((m.left, end)),
            plus_x: end + arrow,
            last_first,
        }
    }

    pub fn can_scroll_left(&self) -> bool {
        self.first > 0
    }

    pub fn can_scroll_right(&self) -> bool {
        self.first < self.last_first
    }

    /// The first tab after scrolling by `by` tabs; `None` if that changes nothing.
    pub fn scrolled(&self, by: isize) -> Option<usize> {
        let first = self.first.saturating_add_signed(by).min(self.last_first);
        (first != self.first).then_some(first)
    }

    /// One click on an arrow: the next tabs, with one of the previous ones still in sight.
    pub fn page(&self) -> isize {
        self.tabs.len().saturating_sub(1).max(1) as isize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: TabMetrics = TabMetrics {
        left: 40.0,
        right: 600.0,
        gap: 4.0,
        arrow_w: 18.0,
        plus_w: 24.0,
    };

    fn inside(strip: &TabStrip) {
        for pair in strip.tabs.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0);
        }
        assert!(strip.tabs[0].0 >= M.left);
        assert!(strip.plus_x + M.plus_w <= M.right + 0.01, "{strip:?}");
    }

    #[test]
    fn few_tabs_are_all_shown() {
        let strip = TabStrip::new(&[92.0, 210.0, 100.0], 2, Some(1), M);
        assert_eq!((strip.first, strip.tabs.len()), (0, 3));
        assert_eq!(strip.arrows, None);
        assert_eq!(strip.scrolled(1), None);
        inside(&strip);
    }

    #[test]
    fn the_active_tab_is_shown_whatever_the_widths() {
        let widths: Vec<f32> = (0..20).map(|i| 92.0 + (i * 37 % 118) as f32).collect();
        for first in [0, 7, 19, 40] {
            for tab in 0..widths.len() {
                let strip = TabStrip::new(&widths, first, Some(tab), M);
                let shown = strip.first..strip.first + strip.tabs.len();
                assert!(shown.contains(&tab), "{tab} not in {shown:?}");
                assert!(shown.end <= widths.len());
                inside(&strip);
            }
        }
        // Even if there is hardly room for one.
        let narrow = TabMetrics { right: 200.0, ..M };
        let strip = TabStrip::new(&widths, 0, Some(9), narrow);
        assert_eq!((strip.first, strip.tabs.len()), (9, 1));
        assert!(strip.plus_x + M.plus_w <= 200.0);
    }

    #[test]
    fn all_tabs_can_be_reached() {
        let widths = [150.0; 12];
        let mut strip = TabStrip::new(&widths, 0, Some(0), M);
        assert!(!strip.can_scroll_left() && strip.can_scroll_right());
        let mut seen = strip.tabs.len();
        while let Some(first) = strip.scrolled(strip.page()) {
            assert!(first <= seen, "no tab is skipped");
            strip = TabStrip::new(&widths, first, None, M);
            seen = strip.first + strip.tabs.len();
            inside(&strip);
        }
        assert_eq!(seen, 12);
        assert!(strip.can_scroll_left() && !strip.can_scroll_right());
        assert_eq!(strip.scrolled(-100), Some(0));
    }
}
