//! Row of buttons on the right of the image and PDF toolbars. In a window too narrow for
//! the labels it switches to icons, and leaves out the least needed buttons (all of them
//! have a key) before anything would overlap.

use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::ui::{Palette, Rect};

/// Draws an icon centred on `(cx, cy)`; the last number is the layout scale.
pub type IconFn = fn(&mut Canvas, f32, f32, f32, Color);

pub struct ToolButton<H> {
    pub hit: H,
    /// Shown while there is room, next to the icon if `icon_with_label` is set.
    pub label: String,
    /// Replaces the label in a narrow window. Without one the label stays.
    pub icon: Option<IconFn>,
    pub icon_with_label: bool,
    /// Widest label the button can get, so a changing one does not move its neighbours.
    pub widest: Option<&'static str>,
    /// What the button does, for the status bar while it has no label of its own.
    pub hint: String,
    /// Colour of border and text while the button is switched on.
    pub active: Option<Color>,
    /// Filled with the accent colour.
    pub primary: bool,
    pub enabled: bool,
    /// Starts a new group: more space to the button on its right.
    pub group: bool,
    /// Left out first when even the icons do not fit; 0 stays in any case.
    pub expendable: u8,
}

impl<H> ToolButton<H> {
    pub fn new(hit: H, label: String, icon: Option<IconFn>, enabled: bool) -> Self {
        Self {
            hit,
            hint: label.clone(),
            label,
            icon,
            icon_with_label: false,
            widest: None,
            active: None,
            primary: false,
            enabled,
            group: false,
            expendable: 0,
        }
    }

    fn text(&self, compact: bool) -> Option<&str> {
        let shown = !self.label.is_empty() && (self.icon.is_none() || !compact);
        shown.then_some(self.label.as_str())
    }

    fn icon(&self, compact: bool) -> Option<IconFn> {
        self.icon
            .filter(|_| self.icon_with_label || self.text(compact).is_none())
    }
}

fn label_style<'a>(pal: &'a Palette, bold: bool, color: Color) -> TextStyle<'a> {
    TextStyle {
        font_family: Some(&pal.ui_font),
        monospace: false,
        size: pal.small_sz,
        bold,
        color,
        align: TextAlign::Center,
    }
}

const ICON_LOGICAL: f32 = 16.0;

fn icon_px(pal: &Palette) -> i32 {
    (ICON_LOGICAL * pal.s).round() as i32
}

/// Space between icon and label of one button.
fn icon_gap(pal: &Palette) -> i32 {
    (3.0 * pal.s).round() as i32
}

fn width<H>(text: &mut TextEngine, pal: &Palette, b: &ToolButton<H>, compact: bool) -> i32 {
    let s = pal.s;
    let mut w = 0;
    if let Some(label) = b.text(compact) {
        // Measured bold whatever the state, so switching a button on does not move others.
        let style = label_style(pal, true, pal.text_pri);
        w += text.measure_width(b.widest.unwrap_or(label), style).ceil() as i32;
        if b.icon(compact).is_some() {
            w += icon_px(pal) + icon_gap(pal);
        }
        w += (14.0 * s).round() as i32;
    }
    let min = if compact { 28.0 } else { 34.0 };
    w.max((min * s).round() as i32)
}

/// Positions for `buttons` (given right to left) between `left` and `right`: whether icons
/// replace the labels, and for each button its x and width, or `None` if it is left out.
fn layout<H>(
    text: &mut TextEngine,
    pal: &Palette,
    buttons: &[ToolButton<H>],
    left: i32,
    right: i32,
) -> (bool, Vec<Option<(i32, i32)>>) {
    let gap = (5.0 * pal.s).round() as i32;
    let group = (4.0 * pal.s).round() as i32;
    let mut compact = false;
    let mut shown = vec![true; buttons.len()];
    loop {
        let mut x = right;
        let mut places = Vec::with_capacity(buttons.len());
        for (b, shown) in buttons.iter().zip(&shown) {
            if !shown {
                places.push(None);
                continue;
            }
            if x < right {
                x -= gap + if b.group { group } else { 0 };
            }
            let w = width(text, pal, b, compact);
            x -= w;
            places.push(Some((x, w)));
        }
        if x >= left {
            return (compact, places);
        }
        if !compact {
            compact = true;
            continue;
        }
        let next = (0..buttons.len())
            .filter(|&i| shown[i] && buttons[i].expendable > 0)
            .max_by_key(|&i| buttons[i].expendable);
        match next {
            Some(i) => shown[i] = false,
            None => return (compact, places),
        }
    }
}

/// Draws `buttons` (given right to left) into the bar between `left` and `right`. Returns
/// the left edge of the row and the hint for a hovered button without label.
#[allow(clippy::too_many_arguments)]
pub fn draw_buttons<H: Copy + PartialEq>(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    buttons: &[ToolButton<H>],
    left: i32,
    right: i32,
    bar_h: i32,
    hovered: Option<H>,
    hit_zones: &mut Vec<(Rect, H)>,
) -> (i32, Option<String>) {
    let s = pal.s;
    let h = (26.0 * s).round() as i32;
    let y = (bar_h - h) / 2;
    let (compact, places) = layout(text, pal, buttons, left, right);
    let mut edge = right;
    let mut hint = None;
    for (b, place) in buttons.iter().zip(places) {
        let Some((x, w)) = place else {
            continue;
        };
        edge = x;
        let r = Rect { x, y, w, h };
        let hov = b.enabled && hovered == Some(b.hit);
        let primary = b.primary && b.enabled;
        let fill = match (primary, hov) {
            (true, true) => pal.accent.with_alpha(230),
            (true, false) => pal.accent,
            (false, true) => pal.hover_bg,
            (false, false) => pal.bar_bg,
        };
        let (xf, yf, wf, hf) = (x as f32, y as f32, w as f32, h as f32);
        canvas.fill_rounded_rect(xf, yf, wf, hf, pal.r_sm, fill);
        if !primary {
            let line = b.active.unwrap_or(pal.border);
            canvas.stroke_rounded_rect(xf, yf, wf, hf, pal.r_sm, pal.line_t as f32, line);
        }
        let fg = if !b.enabled {
            pal.text_mut
        } else if primary {
            pal.accent_txt
        } else {
            b.active.unwrap_or(pal.text_pri)
        };
        let style = label_style(pal, primary || b.active.is_some(), fg);
        let label = b.text(compact);
        match (b.icon(compact), label) {
            (Some(icon), Some(label)) => {
                let text_w = text.measure_width(label, style).ceil() as i32;
                let start = x + (w - icon_px(pal) - icon_gap(pal) - text_w) / 2;
                let cx = start as f32 + icon_px(pal) as f32 * 0.5;
                icon(canvas, cx, yf + hf * 0.5, s, fg);
                let tx = start + icon_px(pal) + icon_gap(pal);
                let style = TextStyle {
                    align: TextAlign::Left,
                    ..style
                };
                text.draw_text(canvas, label, tx, y, (x + w - tx).max(1), h, style);
            }
            (Some(icon), None) => icon(canvas, xf + wf * 0.5, yf + hf * 0.5, s, fg),
            (None, Some(label)) => text.draw_text(canvas, label, x, y, w, h, style),
            (None, None) => {}
        }
        if b.enabled {
            hit_zones.push((r, b.hit));
        }
        if hov && (label.is_none() || b.icon_with_label) {
            hint = Some(b.hint.clone());
        }
    }
    (edge, hint)
}

/// Icons drawn as lines, so no symbol font is needed.
pub mod icon {
    use super::*;

    fn stroke(s: f32) -> f32 {
        (1.5 * s).max(1.2)
    }

    /// Open polylines given in logical pixels around the centre.
    fn lines(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color, paths: &[&[(f32, f32)]]) {
        for path in paths {
            let pts: Vec<(f32, f32)> = path.iter().map(|(x, y)| (cx + x * s, cy + y * s)).collect();
            canvas.draw_polyline_aa(&pts, stroke(s), col);
        }
    }

    pub fn flip_v(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[(0.0, -5.2), (0.0, 5.2)],
                &[(-2.6, -2.6), (0.0, -5.2), (2.6, -2.6)],
                &[(-2.6, 2.6), (0.0, 5.2), (2.6, 2.6)],
            ],
        );
    }

    pub fn flip_h(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[(-5.2, 0.0), (5.2, 0.0)],
                &[(-2.6, -2.6), (-5.2, 0.0), (-2.6, 2.6)],
                &[(2.6, -2.6), (5.2, 0.0), (2.6, 2.6)],
            ],
        );
    }

    /// Three quarters of a circle with an arrow head; `dir` is 1 for clockwise.
    fn rotate(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color, dir: f32) {
        use std::f32::consts::{FRAC_PI_4, PI};
        let r = 4.6;
        let arc: Vec<(f32, f32)> = (0..=12)
            .map(|i| {
                let a = FRAC_PI_4 + (i as f32 / 12.0) * 1.5 * PI;
                (dir * r * a.cos(), r * a.sin())
            })
            .collect();
        let (ex, ey) = arc[12];
        let head = [
            (ex - dir * 2.6, ey - 0.5),
            (ex, ey),
            (ex + dir * 0.5, ey - 2.6),
        ];
        lines(canvas, cx, cy, s, col, &[&arc, &head]);
    }

    pub fn rotate_cw(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        rotate(canvas, cx, cy, s, col, 1.0);
    }

    pub fn rotate_ccw(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        rotate(canvas, cx, cy, s, col, -1.0);
    }

    /// Floppy disk.
    pub fn save(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[
                    (-5.0, -5.0),
                    (3.0, -5.0),
                    (5.0, -3.0),
                    (5.0, 5.0),
                    (-5.0, 5.0),
                    (-5.0, -5.0),
                ],
                &[(-2.5, -5.0), (-2.5, -2.0), (2.0, -2.0), (2.0, -5.0)],
                &[(-2.8, 5.0), (-2.8, 1.2), (2.8, 1.2), (2.8, 5.0)],
            ],
        );
    }

    /// Two sheets.
    pub fn copy(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[
                    (-2.0, -2.0),
                    (5.0, -2.0),
                    (5.0, 5.5),
                    (-2.0, 5.5),
                    (-2.0, -2.0),
                ],
                &[
                    (-2.0, 2.0),
                    (-5.0, 2.0),
                    (-5.0, -5.5),
                    (2.0, -5.5),
                    (2.0, -2.0),
                ],
            ],
        );
    }

    /// Back to the start.
    pub fn reset(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[(-5.2, -4.5), (-5.2, 4.5)],
                &[(5.2, 0.0), (-2.2, 0.0)],
                &[(1.0, -3.2), (-2.2, 0.0), (1.0, 3.2)],
            ],
        );
    }

    /// Four corners.
    pub fn fit(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let corner = |x: f32, y: f32| [(x * 5.2, y * 2.2), (x * 5.2, y * 5.2), (x * 2.2, y * 5.2)];
        for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            lines(canvas, cx, cy, s, col, &[&corner(x, y)]);
        }
    }

    /// Arrow between two edges.
    pub fn fit_width(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[(-6.0, -4.5), (-6.0, 4.5)],
                &[(6.0, -4.5), (6.0, 4.5)],
                &[(-3.6, 0.0), (3.6, 0.0)],
                &[(-1.6, -2.0), (-3.6, 0.0), (-1.6, 2.0)],
                &[(1.6, -2.0), (3.6, 0.0), (1.6, 2.0)],
            ],
        );
    }

    pub fn play(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[&[(-3.2, -4.8), (4.8, 0.0), (-3.2, 4.8), (-3.2, -4.8)]],
        );
    }

    pub fn pause(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[&[(-2.4, -4.5), (-2.4, 4.5)], &[(2.4, -4.5), (2.4, 4.5)]],
        );
    }

    pub fn info(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let ring: Vec<(f32, f32)> = (0..=20)
            .map(|i| {
                let a = i as f32 / 20.0 * std::f32::consts::TAU;
                (5.8 * a.cos(), 5.8 * a.sin())
            })
            .collect();
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &ring,
                &[(0.0, -0.8), (0.0, 3.0)],
                &[(0.0, -3.2), (0.0, -2.4)],
            ],
        );
    }

    /// Two overlapping corners.
    pub fn crop(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[(-3.0, -6.0), (-3.0, 3.0), (6.0, 3.0)],
                &[(-6.0, -3.0), (3.0, -3.0), (3.0, 6.0)],
            ],
        );
    }

    /// Magnifying glass.
    pub fn search(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let ring: Vec<(f32, f32)> = (0..=16)
            .map(|i| {
                let a = i as f32 / 16.0 * std::f32::consts::TAU;
                (-1.2 + 3.8 * a.cos(), -1.2 + 3.8 * a.sin())
            })
            .collect();
        lines(canvas, cx, cy, s, col, &[&ring, &[(1.6, 1.6), (5.4, 5.4)]]);
    }

    /// Side panel.
    pub fn sidebar(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        lines(
            canvas,
            cx,
            cy,
            s,
            col,
            &[
                &[
                    (-5.8, -4.8),
                    (5.8, -4.8),
                    (5.8, 4.8),
                    (-5.8, 4.8),
                    (-5.8, -4.8),
                ],
                &[(-1.6, -4.8), (-1.6, 4.8)],
            ],
        );
    }
}
