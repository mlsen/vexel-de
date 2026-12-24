//! Row layout of the sidebar: places, bookmarks and drives, then the network section.
//! If not all rows fit, the list scrolls by whole rows.

use std::ops::Range;

use crate::fs_ops::SidebarPlace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// Index into the places.
    Place(usize),
    NetworkHeader,
    /// Index into the mounted shares.
    Mount(usize),
    /// Index into the saved shares.
    Saved(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub item: Item,
    /// Space above the row, holding a divider. Left out for the top row in view.
    pub lead: i32,
    pub h: i32,
}

/// Heights in buffer pixels.
#[derive(Debug, Clone, Copy)]
pub struct Metrics {
    /// An entry including the gap below it.
    pub entry: i32,
    pub header: i32,
    pub group_lead: i32,
    pub header_lead: i32,
}

pub fn rows(
    places: &[SidebarPlace],
    mounts: usize,
    saved: impl Iterator<Item = usize>,
    m: Metrics,
) -> Vec<Row> {
    let entry = |item| Row {
        item,
        lead: 0,
        h: m.entry,
    };
    let mut out = Vec::with_capacity(places.len() + mounts + 1);
    for (i, p) in places.iter().enumerate() {
        let new_group = i > 0 && places[i - 1].kind.group() != p.kind.group();
        out.push(Row {
            lead: if new_group { m.group_lead } else { 0 },
            ..entry(Item::Place(i))
        });
    }
    out.push(Row {
        item: Item::NetworkHeader,
        lead: m.header_lead,
        h: m.header,
    });
    out.extend((0..mounts).map(|i| entry(Item::Mount(i))));
    out.extend(saved.map(|i| entry(Item::Saved(i))));
    out
}

/// How far the list can scroll: the first top row with which the last row is in view.
pub fn max_scroll(rows: &[Row], view_h: i32) -> usize {
    let mut used = 0;
    let mut top = rows.len();
    for (i, r) in rows.iter().enumerate().rev() {
        if used + r.h > view_h {
            break;
        }
        used += r.h + r.lead;
        top = i;
    }
    // At least one row, however small the window is.
    top.min(rows.len().saturating_sub(1))
}

/// The rows in view when `scroll` is the top one.
pub fn visible(rows: &[Row], view_h: i32, scroll: usize) -> Range<usize> {
    let top = scroll.min(max_scroll(rows, view_h));
    let mut used = 0;
    let mut end = top;
    for r in &rows[top..] {
        used += r.h + if end > top { r.lead } else { 0 };
        if used > view_h {
            break;
        }
        end += 1;
    }
    top..end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_ops::PlaceKind;

    const M: Metrics = Metrics {
        entry: 30,
        header: 22,
        group_lead: 10,
        header_lead: 16,
    };

    /// Eight standard places, three bookmarks, two drives, one mounted and one saved share.
    fn sample() -> Vec<Row> {
        let place = |kind| SidebarPlace {
            kind,
            ..SidebarPlace::new(String::new(), "", Default::default())
        };
        let mut places = vec![place(PlaceKind::Standard); 8];
        places.extend(vec![place(PlaceKind::Bookmark { missing: false }); 3]);
        places.extend((0..2).map(|idx| {
            place(PlaceKind::Drive {
                idx,
                mounted: true,
                can_eject: true,
            })
        }));
        rows(&places, 1, [4].into_iter(), M)
    }

    #[test]
    fn everything_is_shown_if_it_fits() {
        let rows = sample();
        assert_eq!(rows.len(), 16);
        let total = 15 * 30 + 22 + 2 * 10 + 16;
        assert_eq!(rows.iter().map(|r| r.h + r.lead).sum::<i32>(), total);
        assert_eq!(max_scroll(&rows, total), 0);
        assert_eq!(visible(&rows, total, 3), 0..16);
        assert_eq!(rows[13].item, Item::NetworkHeader);
        assert_eq!(rows[15].item, Item::Saved(4));
    }

    #[test]
    fn every_row_can_be_scrolled_into_view() {
        let rows = sample();
        for view_h in [10, 30, 31, 100, 299, 300, 450, 507] {
            let max = max_scroll(&rows, view_h);
            assert!(max > 0, "{view_h}");
            let mut seen = vec![false; rows.len()];
            for scroll in 0..=max {
                let range = visible(&rows, view_h, scroll);
                assert_eq!(range.start, scroll);
                let used: i32 = rows[range.clone()]
                    .iter()
                    .map(|r| r.h + r.lead)
                    .sum::<i32>()
                    - rows[scroll].lead;
                assert!(used <= view_h);
                seen[range].iter_mut().for_each(|s| *s = true);
            }
            if view_h >= 30 {
                assert!(seen.iter().all(|s| *s), "{view_h}: {seen:?}");
            }
            // Scrolled too far (rows went away): the last row stays at the bottom.
            assert_eq!(visible(&rows, view_h, 99).start, max);
        }
    }
}
