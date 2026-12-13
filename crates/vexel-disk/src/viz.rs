use std::f32::consts::TAU;

use crate::scanner::DiskTree;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VizMode {
    Treemap,
    Sunburst,
}

#[derive(Debug, Clone, Copy)]
pub struct TreemapCell {
    pub node_id: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color_idx: usize,
}

impl TreemapCell {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SunburstArc {
    pub node_id: usize,
    pub ring: u8,
    pub start_angle: f32,
    pub sweep_angle: f32,
    pub inner_r: f32,
    pub outer_r: f32,
    pub color_idx: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct SunburstLayout {
    pub cx: f32,
    pub cy: f32,
    pub hub_r: f32,
}

/// Computes a Bruls–Huizing–van Wijk squarified treemap layout for the direct children of `root_id`.
pub fn compute_squarified_treemap(
    tree: &DiskTree,
    root_id: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Vec<TreemapCell> {
    let mut out = Vec::new();
    if w <= 2.0 || h <= 2.0 {
        return out;
    }
    let Some(root) = tree.node(root_id) else {
        return out;
    };

    let items: Vec<(usize, f64, usize)> = root
        .children
        .iter()
        .enumerate()
        .filter_map(|(idx, &cid)| {
            let n = tree.node(cid)?;
            (n.size_bytes > 0).then_some((cid, n.size_bytes as f64, idx))
        })
        .collect();

    if items.is_empty() {
        return out;
    }

    let total: f64 = items.iter().map(|i| i.1).sum();
    if total <= 0.0 {
        return out;
    }

    let total_area = (w as f64) * (h as f64);
    let mut scaled: Vec<(usize, f64, usize)> = items
        .into_iter()
        .map(|(id, sz, ci)| (id, (sz / total) * total_area, ci))
        .collect();

    let mut rx = x as f64;
    let mut ry = y as f64;
    let mut rw = w as f64;
    let mut rh = h as f64;

    let mut idx = 0usize;
    while idx < scaled.len() && rw > 1.0 && rh > 1.0 {
        let short_side = rw.min(rh);
        let mut row: Vec<(usize, f64, usize)> = Vec::new();
        let mut row_sum = 0.0f64;
        let mut best_worst = f64::INFINITY;

        while idx < scaled.len() {
            let cand = scaled[idx];
            let next_sum = row_sum + cand.1;
            let next_worst = worst_aspect_ratio(&row, cand.1, next_sum, short_side);
            if row.is_empty() || next_worst <= best_worst {
                row.push(cand);
                row_sum = next_sum;
                best_worst = next_worst;
                idx += 1;
            } else {
                break;
            }
        }

        if row_sum <= 0.0 {
            break;
        }

        if rw >= rh {
            // Lay out vertical column on the left side of the remaining rectangle
            let strip_w = (row_sum / rh).min(rw);
            let mut cy = ry;
            for (cid, area, ci) in row {
                let cell_h = (area / strip_w).min((ry + rh - cy).max(0.0));
                if strip_w >= 2.0 && cell_h >= 2.0 {
                    out.push(TreemapCell {
                        node_id: cid,
                        x: rx as f32,
                        y: cy as f32,
                        w: strip_w as f32,
                        h: cell_h as f32,
                        color_idx: ci,
                    });
                }
                cy += cell_h;
            }
            rx += strip_w;
            rw = (rw - strip_w).max(0.0);
        } else {
            // Lay out horizontal row on the top side of the remaining rectangle
            let strip_h = (row_sum / rw).min(rh);
            let mut cx = rx;
            for (cid, area, ci) in row {
                let cell_w = (area / strip_h).min((rx + rw - cx).max(0.0));
                if cell_w >= 2.0 && strip_h >= 2.0 {
                    out.push(TreemapCell {
                        node_id: cid,
                        x: cx as f32,
                        y: ry as f32,
                        w: cell_w as f32,
                        h: strip_h as f32,
                        color_idx: ci,
                    });
                }
                cx += cell_w;
            }
            ry += strip_h;
            rh = (rh - strip_h).max(0.0);
        }

        // Prevent unused_mut lint while keeping clear ownership
        let _ = &mut scaled;
    }

    out
}

fn worst_aspect_ratio(
    existing: &[(usize, f64, usize)],
    cand_area: f64,
    sum: f64,
    short_side: f64,
) -> f64 {
    if sum <= 0.0 || short_side <= 0.0 {
        return f64::INFINITY;
    }
    let mut min_a = cand_area;
    let mut max_a = cand_area;
    for &(_, a, _) in existing {
        if a < min_a {
            min_a = a;
        }
        if a > max_a {
            max_a = a;
        }
    }
    if min_a <= 0.0 {
        return f64::INFINITY;
    }
    let s2 = sum * sum;
    let w2 = short_side * short_side;
    (w2 * max_a / s2).max(s2 / (w2 * min_a))
}

/// Computes multi-ring sunburst arcs (up to `max_rings` concentric rings) for `root_id`.
pub fn compute_sunburst_arcs(
    tree: &DiskTree,
    root_id: usize,
    hub_r: f32,
    max_r: f32,
    max_rings: u8,
) -> Vec<SunburstArc> {
    let mut out = Vec::new();
    if max_r <= hub_r + 6.0 || max_rings == 0 {
        return out;
    }
    let ring_gap = 2.0f32;
    let ring_w = ((max_r - hub_r) - ring_gap * (max_rings as f32)) / (max_rings as f32);
    if ring_w < 6.0 {
        return out;
    }

    #[allow(clippy::too_many_arguments)]
    fn recurse(
        tree: &DiskTree,
        node_id: usize,
        ring: u8,
        max_rings: u8,
        start_angle: f32,
        avail_sweep: f32,
        hub_r: f32,
        ring_w: f32,
        ring_gap: f32,
        inherited_color: Option<usize>,
        out: &mut Vec<SunburstArc>,
    ) {
        if ring >= max_rings || avail_sweep < 0.025 {
            return;
        }
        let Some(node) = tree.node(node_id) else {
            return;
        };
        let total: u64 = node
            .children
            .iter()
            .filter_map(|&cid| tree.node(cid))
            .map(|n| n.size_bytes)
            .sum();
        if total == 0 {
            return;
        }
        let inner_r = hub_r + ring_gap + (ring as f32) * (ring_w + ring_gap);
        let outer_r = inner_r + ring_w;
        let mut cursor = start_angle;

        for (idx, &cid) in node.children.iter().enumerate() {
            let Some(child) = tree.node(cid) else {
                continue;
            };
            if child.size_bytes == 0 {
                continue;
            }
            let sweep = avail_sweep * (child.size_bytes as f64 / total as f64) as f32;
            if sweep < 0.018 {
                cursor += sweep;
                continue;
            }
            let color_idx = inherited_color.unwrap_or(idx);
            out.push(SunburstArc {
                node_id: cid,
                ring,
                start_angle: cursor,
                sweep_angle: sweep,
                inner_r,
                outer_r,
                color_idx,
            });
            if child.is_dir && !child.children.is_empty() && ring + 1 < max_rings {
                recurse(
                    tree,
                    cid,
                    ring + 1,
                    max_rings,
                    cursor,
                    sweep,
                    hub_r,
                    ring_w,
                    ring_gap,
                    Some(color_idx),
                    out,
                );
            }
            cursor += sweep;
        }
    }

    recurse(
        tree,
        root_id,
        0,
        max_rings,
        -std::f32::consts::FRAC_PI_2,
        TAU,
        hub_r,
        ring_w,
        ring_gap,
        None,
        &mut out,
    );
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SunburstHit {
    Hub,
    Arc(usize), // node_id
}

pub fn hit_test_sunburst(
    layout: SunburstLayout,
    arcs: &[SunburstArc],
    px: f32,
    py: f32,
) -> Option<SunburstHit> {
    let dx = px - layout.cx;
    let dy = py - layout.cy;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist <= layout.hub_r {
        return Some(SunburstHit::Hub);
    }
    let mut angle = dy.atan2(dx);
    // Normalize into [-PI/2, -PI/2 + TAU) to match compute_sunburst_arcs start_angle
    let base = -std::f32::consts::FRAC_PI_2;
    while angle < base {
        angle += TAU;
    }
    while angle >= base + TAU {
        angle -= TAU;
    }

    for arc in arcs {
        if dist >= arc.inner_r
            && dist <= arc.outer_r
            && angle >= arc.start_angle
            && angle <= arc.start_angle + arc.sweep_angle
        {
            return Some(SunburstHit::Arc(arc.node_id));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::DiskNode;
    use std::path::PathBuf;

    fn sample_tree() -> DiskTree {
        DiskTree {
            root_path: PathBuf::from("/tmp/sample"),
            nodes: vec![
                DiskNode {
                    name: "sample".into(),
                    is_dir: true,
                    size_bytes: 1000,
                    item_count: 4,
                    parent: None,
                    children: vec![1, 2, 3],
                },
                DiskNode {
                    name: "big".into(),
                    is_dir: true,
                    size_bytes: 600,
                    item_count: 2,
                    parent: Some(0),
                    children: vec![4],
                },
                DiskNode {
                    name: "med".into(),
                    is_dir: false,
                    size_bytes: 300,
                    item_count: 1,
                    parent: Some(0),
                    children: vec![],
                },
                DiskNode {
                    name: "small".into(),
                    is_dir: false,
                    size_bytes: 100,
                    item_count: 1,
                    parent: Some(0),
                    children: vec![],
                },
                DiskNode {
                    name: "inner".into(),
                    is_dir: false,
                    size_bytes: 600,
                    item_count: 1,
                    parent: Some(1),
                    children: vec![],
                },
            ],
            scan_duration_ms: 5,
            skipped_errors: 0,
        }
    }

    #[test]
    fn squarified_treemap_preserves_total_area_and_bounds() {
        let tree = sample_tree();
        let cells = compute_squarified_treemap(&tree, 0, 10.0, 20.0, 400.0, 200.0);
        assert_eq!(cells.len(), 3);
        let sum_area: f32 = cells.iter().map(|c| c.w * c.h).sum();
        assert!((sum_area - 80_000.0).abs() < 10.0);
        for c in &cells {
            assert!(c.x >= 9.9 && c.y >= 19.9);
            assert!(c.x + c.w <= 410.1 && c.y + c.h <= 220.1);
        }
    }

    #[test]
    fn sunburst_generates_nested_rings_and_hit_tests_accurately() {
        let tree = sample_tree();
        let arcs = compute_sunburst_arcs(&tree, 0, 30.0, 120.0, 3);
        // 3 top-level arcs + 1 nested arc inside `big`
        assert_eq!(arcs.len(), 4);
        let layout = SunburstLayout {
            cx: 200.0,
            cy: 200.0,
            hub_r: 30.0,
        };
        assert_eq!(hit_test_sunburst(layout, &arcs, 200.0, 200.0), Some(SunburstHit::Hub));
        // Right side (angle 0) falls inside `big` (60% sweep starting at -PI/2 -> covers -PI/2..+0.7*PI)
        let ring0_mid_r = (arcs[0].inner_r + arcs[0].outer_r) * 0.5;
        assert_eq!(
            hit_test_sunburst(layout, &arcs, 200.0 + ring0_mid_r, 200.0),
            Some(SunburstHit::Arc(1))
        );
    }
}
