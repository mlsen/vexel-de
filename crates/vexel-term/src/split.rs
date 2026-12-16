/// Binary split-pane layout tree for `vexel-term`.
///
/// Supports arbitrary recursive splits in both directions:
/// - `SplitAxis::SideBySide` (`Ctrl+Shift+E`): left & right panes separated by a vertical divider
/// - `SplitAxis::TopBottom` (`Ctrl+Shift+O`): top & bottom panes separated by a horizontal divider
pub type PaneId = u64;
pub type SplitId = u64;

pub const MIN_SPLIT_RATIO: f32 = 0.15;
pub const MAX_SPLIT_RATIO: f32 = 0.85;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// Side-by-side panes (left | right) with a vertical divider.
    SideBySide,
    /// Stacked panes (top / bottom) with a horizontal divider.
    TopBottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl PaneRect {
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn center_x(&self) -> i32 {
        self.x + self.w / 2
    }

    pub fn center_y(&self) -> i32 {
        self.y + self.h / 2
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneLayout {
    pub pane_id: PaneId,
    pub rect: PaneRect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DividerLayout {
    pub split_id: SplitId,
    pub axis: SplitAxis,
    pub rect: PaneRect,
    pub container: PaneRect,
}

impl DividerLayout {
    /// Hit-test the divider with a generous grab margin (`half_margin` px on each side).
    pub fn hit_test(&self, px: i32, py: i32, half_margin: i32) -> bool {
        let m = half_margin.max(0);
        match self.axis {
            SplitAxis::SideBySide => {
                px >= self.rect.x - m
                    && px < self.rect.right() + m
                    && py >= self.rect.y
                    && py < self.rect.bottom()
            }
            SplitAxis::TopBottom => {
                px >= self.rect.x
                    && px < self.rect.right()
                    && py >= self.rect.y - m
                    && py < self.rect.bottom() + m
            }
        }
    }

    /// Compute the new clamped split ratio for a pointer position `(px, py)` in physical pixels.
    pub fn ratio_for_pointer(&self, px: i32, py: i32) -> f32 {
        let raw = match self.axis {
            SplitAxis::SideBySide => {
                let span = self.container.w.max(1) as f32;
                (px - self.container.x) as f32 / span
            }
            SplitAxis::TopBottom => {
                let span = self.container.h.max(1) as f32;
                (py - self.container.y) as f32 / span
            }
        };
        raw.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SplitNode {
    Leaf(PaneId),
    Split {
        id: SplitId,
        axis: SplitAxis,
        ratio: f32,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// The target pane was not present in the tree.
    NotFound,
    /// The target pane was the only leaf in the tree.
    RemovedLast,
    /// The target pane was removed; suggests the best neighboring pane to focus next.
    Removed { fallback_focus: PaneId },
}

impl SplitNode {
    pub fn leaf(id: PaneId) -> Self {
        Self::Leaf(id)
    }

    pub fn first_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    pub fn last_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { second, .. } => second.last_leaf(),
        }
    }

    #[cfg(test)]
    pub fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }

    pub fn contains_leaf(&self, target: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == target,
            Self::Split { first, second, .. } => {
                first.contains_leaf(target) || second.contains_leaf(target)
            }
        }
    }

    /// Replace `Leaf(target)` with a `Split` containing `Leaf(target)` and `Leaf(new_pane)`.
    pub fn split_leaf(
        &mut self,
        target: PaneId,
        new_pane: PaneId,
        split_id: SplitId,
        axis: SplitAxis,
    ) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split {
                    id: split_id,
                    axis,
                    ratio: 0.5,
                    first: Box::new(Self::Leaf(target)),
                    second: Box::new(Self::Leaf(new_pane)),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split_leaf(target, new_pane, split_id, axis)
                    || second.split_leaf(target, new_pane, split_id, axis)
            }
        }
    }

    /// Remove `target` from the tree, collapsing its parent split into the remaining sibling.
    pub fn remove_leaf(&mut self, target: PaneId) -> RemoveOutcome {
        match self {
            Self::Leaf(id) => {
                if *id == target {
                    RemoveOutcome::RemovedLast
                } else {
                    RemoveOutcome::NotFound
                }
            }
            Self::Split { first, second, .. } => {
                if matches!(first.as_ref(), Self::Leaf(id) if *id == target) {
                    let replacement = std::mem::replace(second.as_mut(), Self::Leaf(0));
                    let focus = replacement.first_leaf();
                    *self = replacement;
                    return RemoveOutcome::Removed {
                        fallback_focus: focus,
                    };
                }
                if matches!(second.as_ref(), Self::Leaf(id) if *id == target) {
                    let replacement = std::mem::replace(first.as_mut(), Self::Leaf(0));
                    let focus = replacement.last_leaf();
                    *self = replacement;
                    return RemoveOutcome::Removed {
                        fallback_focus: focus,
                    };
                }
                match first.remove_leaf(target) {
                    RemoveOutcome::NotFound => second.remove_leaf(target),
                    outcome => outcome,
                }
            }
        }
    }

    /// Update the split ratio for a specific divider node.
    pub fn set_ratio(&mut self, target_split: SplitId, ratio: f32) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split {
                id,
                ratio: r,
                first,
                second,
                ..
            } => {
                if *id == target_split {
                    *r = ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
                    true
                } else {
                    first.set_ratio(target_split, ratio) || second.set_ratio(target_split, ratio)
                }
            }
        }
    }

    /// Adjust the nearest ancestor split of `target_pane` along `axis` by `delta`.
    pub fn resize_pane(&mut self, target_pane: PaneId, axis: SplitAxis, delta: f32) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split {
                axis: node_axis,
                ratio,
                first,
                second,
                ..
            } => {
                let in_first = first.contains_leaf(target_pane);
                let in_second = !in_first && second.contains_leaf(target_pane);
                if !in_first && !in_second {
                    return false;
                }
                let child_handled = if in_first {
                    first.resize_pane(target_pane, axis, delta)
                } else {
                    second.resize_pane(target_pane, axis, delta)
                };
                if child_handled {
                    return true;
                }
                if *node_axis == axis {
                    *ratio = (*ratio + delta).clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
                    return true;
                }
                false
            }
        }
    }

    /// Compute physical-pixel bounding rectangles for every leaf pane and every split divider.
    pub fn layout(
        &self,
        bounds: PaneRect,
        divider_px: i32,
        panes_out: &mut Vec<PaneLayout>,
        dividers_out: &mut Vec<DividerLayout>,
    ) {
        match self {
            Self::Leaf(id) => {
                panes_out.push(PaneLayout {
                    pane_id: *id,
                    rect: bounds,
                });
            }
            Self::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let div = divider_px.max(1);
                match axis {
                    SplitAxis::SideBySide => {
                        let avail = (bounds.w - div).max(2);
                        let first_w =
                            ((avail as f32 * *ratio).round() as i32).clamp(1, (avail - 1).max(1));
                        let second_w = (bounds.w - div - first_w).max(1);
                        let first_rect = PaneRect {
                            x: bounds.x,
                            y: bounds.y,
                            w: first_w,
                            h: bounds.h,
                        };
                        let div_rect = PaneRect {
                            x: bounds.x + first_w,
                            y: bounds.y,
                            w: div,
                            h: bounds.h,
                        };
                        let second_rect = PaneRect {
                            x: bounds.x + first_w + div,
                            y: bounds.y,
                            w: second_w,
                            h: bounds.h,
                        };
                        dividers_out.push(DividerLayout {
                            split_id: *id,
                            axis: *axis,
                            rect: div_rect,
                            container: bounds,
                        });
                        first.layout(first_rect, div, panes_out, dividers_out);
                        second.layout(second_rect, div, panes_out, dividers_out);
                    }
                    SplitAxis::TopBottom => {
                        let avail = (bounds.h - div).max(2);
                        let first_h =
                            ((avail as f32 * *ratio).round() as i32).clamp(1, (avail - 1).max(1));
                        let second_h = (bounds.h - div - first_h).max(1);
                        let first_rect = PaneRect {
                            x: bounds.x,
                            y: bounds.y,
                            w: bounds.w,
                            h: first_h,
                        };
                        let div_rect = PaneRect {
                            x: bounds.x,
                            y: bounds.y + first_h,
                            w: bounds.w,
                            h: div,
                        };
                        let second_rect = PaneRect {
                            x: bounds.x,
                            y: bounds.y + first_h + div,
                            w: bounds.w,
                            h: second_h,
                        };
                        dividers_out.push(DividerLayout {
                            split_id: *id,
                            axis: *axis,
                            rect: div_rect,
                            container: bounds,
                        });
                        first.layout(first_rect, div, panes_out, dividers_out);
                        second.layout(second_rect, div, panes_out, dividers_out);
                    }
                }
            }
        }
    }
}

/// Find the closest neighboring pane in `dir` relative to `active_id` using the computed 2D layout.
pub fn find_neighbor(
    layouts: &[PaneLayout],
    active_id: PaneId,
    dir: FocusDirection,
) -> Option<PaneId> {
    let active = layouts.iter().find(|p| p.pane_id == active_id)?.rect;
    let mut best: Option<(i32, i32, PaneId)> = None;

    for cand in layouts {
        if cand.pane_id == active_id {
            continue;
        }
        let r = cand.rect;
        let (primary_dist, overlap, secondary_dist) = match dir {
            FocusDirection::Right => {
                if r.x < active.right() - 2 {
                    continue;
                }
                let ov = active.bottom().min(r.bottom()) - active.y.max(r.y);
                (
                    (r.x - active.right()).max(0),
                    ov,
                    (r.center_y() - active.center_y()).abs(),
                )
            }
            FocusDirection::Left => {
                if r.right() > active.x + 2 {
                    continue;
                }
                let ov = active.bottom().min(r.bottom()) - active.y.max(r.y);
                (
                    (active.x - r.right()).max(0),
                    ov,
                    (r.center_y() - active.center_y()).abs(),
                )
            }
            FocusDirection::Down => {
                if r.y < active.bottom() - 2 {
                    continue;
                }
                let ov = active.right().min(r.right()) - active.x.max(r.x);
                (
                    (r.y - active.bottom()).max(0),
                    ov,
                    (r.center_x() - active.center_x()).abs(),
                )
            }
            FocusDirection::Up => {
                if r.bottom() > active.y + 2 {
                    continue;
                }
                let ov = active.right().min(r.right()) - active.x.max(r.x);
                (
                    (active.y - r.bottom()).max(0),
                    ov,
                    (r.center_x() - active.center_x()).abs(),
                )
            }
        };

        if overlap <= 0 {
            continue;
        }

        let score = (primary_dist, secondary_dist, cand.pane_id);
        if best
            .map(|b| (score.0, score.1) < (b.0, b.1))
            .unwrap_or(true)
        {
            best = Some(score);
        }
    }

    best.map(|(_, _, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_side_by_side_and_top_bottom_layout() {
        let mut tree = SplitNode::leaf(1);
        assert!(tree.split_leaf(1, 2, 10, SplitAxis::SideBySide));
        assert!(tree.split_leaf(2, 3, 11, SplitAxis::TopBottom));
        assert_eq!(tree.leaf_count(), 3);

        let bounds = PaneRect {
            x: 0,
            y: 60,
            w: 1004,
            h: 604,
        };
        let mut panes = Vec::new();
        let mut divs = Vec::new();
        tree.layout(bounds, 4, &mut panes, &mut divs);

        assert_eq!(panes.len(), 3);
        assert_eq!(divs.len(), 2);

        let p1 = panes.iter().find(|p| p.pane_id == 1).unwrap().rect;
        let p2 = panes.iter().find(|p| p.pane_id == 2).unwrap().rect;
        let p3 = panes.iter().find(|p| p.pane_id == 3).unwrap().rect;

        assert_eq!(
            p1,
            PaneRect {
                x: 0,
                y: 60,
                w: 500,
                h: 604
            }
        );
        assert_eq!(
            p2,
            PaneRect {
                x: 504,
                y: 60,
                w: 500,
                h: 300
            }
        );
        assert_eq!(
            p3,
            PaneRect {
                x: 504,
                y: 364,
                w: 500,
                h: 300
            }
        );

        // Directional focus navigation across the nested grid
        assert_eq!(find_neighbor(&panes, 2, FocusDirection::Down), Some(3));
        assert_eq!(find_neighbor(&panes, 3, FocusDirection::Up), Some(2));
        assert_eq!(find_neighbor(&panes, 2, FocusDirection::Left), Some(1));
        assert_eq!(find_neighbor(&panes, 3, FocusDirection::Left), Some(1));
        assert!(find_neighbor(&panes, 1, FocusDirection::Right).is_some());
        assert_eq!(find_neighbor(&panes, 1, FocusDirection::Left), None);
    }

    #[test]
    fn remove_leaf_collapses_parent_and_picks_sibling_focus() {
        let mut tree = SplitNode::leaf(1);
        tree.split_leaf(1, 2, 10, SplitAxis::SideBySide);
        tree.split_leaf(2, 3, 11, SplitAxis::TopBottom);

        assert_eq!(
            tree.remove_leaf(3),
            RemoveOutcome::Removed { fallback_focus: 2 }
        );
        assert_eq!(tree.leaf_count(), 2);

        assert_eq!(
            tree.remove_leaf(1),
            RemoveOutcome::Removed { fallback_focus: 2 }
        );
        assert_eq!(tree, SplitNode::leaf(2));
        assert_eq!(tree.remove_leaf(2), RemoveOutcome::RemovedLast);
    }

    #[test]
    fn divider_ratio_clamping_and_keyboard_resize() {
        let mut tree = SplitNode::leaf(1);
        tree.split_leaf(1, 2, 10, SplitAxis::SideBySide);
        assert!(tree.set_ratio(10, 0.99));

        let bounds = PaneRect {
            x: 0,
            y: 0,
            w: 1004,
            h: 400,
        };
        let mut panes = Vec::new();
        let mut divs = Vec::new();
        tree.layout(bounds, 4, &mut panes, &mut divs);
        assert_eq!(panes[0].rect.w, 850);
        assert_eq!(panes[1].rect.w, 150);

        // Keyboard resize moves divider back toward center
        assert!(tree.resize_pane(2, SplitAxis::SideBySide, -0.10));
        panes.clear();
        divs.clear();
        tree.layout(bounds, 4, &mut panes, &mut divs);
        assert_eq!(panes[0].rect.w, 750);
    }
}
