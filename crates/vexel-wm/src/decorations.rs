use smithay::{
    backend::renderer::{
        element::{
            solid::{SolidColorBuffer, SolidColorRenderElement},
            surface::WaylandSurfaceRenderElement,
            Kind,
        },
        gles::GlesRenderer,
    },
    desktop::Window,
    render_elements,
    utils::{Logical, Point, Rectangle, Scale, Size},
};
use vexel_protocol::{SnapZone, Theme};

use crate::state::{parse_hex_rgba, VexelState};

render_elements! {
    pub VexelRenderElement<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Solid = SolidColorRenderElement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResizeEdges {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl ResizeEdges {
    pub fn any(self) -> bool {
        self.top || self.bottom || self.left || self.right
    }
}

#[derive(Debug, Clone)]
pub enum HitResult {
    CloseButton(Window),
    MaximizeButton(Window),
    MinimizeButton(Window),
    Titlebar(Window),
    Resize { window: Window, edges: ResizeEdges },
    Client(Window),
}

pub struct TitlebarLayout {
    pub titlebar: Rectangle<i32, Logical>,
    pub outer: Rectangle<i32, Logical>,
    pub close_btn: Rectangle<i32, Logical>,
    pub max_btn: Rectangle<i32, Logical>,
    pub min_btn: Rectangle<i32, Logical>,
    pub accent_badge: Rectangle<i32, Logical>,
}

pub fn compute_titlebar_layout(
    client_loc: Point<i32, Logical>,
    client_size: Size<i32, Logical>,
    theme: &Theme,
) -> TitlebarLayout {
    let tb_h = theme.scaled_titlebar_height().max(26) as i32;
    let w = client_size.w.max(120);
    let h = client_size.h.max(60);

    let titlebar = Rectangle::new((client_loc.x, client_loc.y - tb_h).into(), (w, tb_h).into());
    let outer = Rectangle::new((client_loc.x, client_loc.y - tb_h).into(), (w, h + tb_h).into());

    let btn_h = (tb_h - 8).max(18);
    let btn_w = ((tb_h as f32) * 1.05).round() as i32;
    let btn_y = titlebar.loc.y + (tb_h - btn_h) / 2;
    let gap = 3;
    let right_pad = 5;

    let close_x = titlebar.loc.x + titlebar.size.w - right_pad - btn_w;
    let max_x = close_x - gap - btn_w;
    let min_x = max_x - gap - btn_w;

    let badge_size = (tb_h - 14).clamp(10, 18);
    let badge_x = titlebar.loc.x + 10;
    let badge_y = titlebar.loc.y + (tb_h - badge_size) / 2;

    TitlebarLayout {
        titlebar,
        outer,
        close_btn: Rectangle::new((close_x, btn_y).into(), (btn_w, btn_h).into()),
        max_btn: Rectangle::new((max_x, btn_y).into(), (btn_w, btn_h).into()),
        min_btn: Rectangle::new((min_x, btn_y).into(), (btn_w, btn_h).into()),
        accent_badge: Rectangle::new((badge_x, badge_y).into(), (badge_size, badge_size).into()),
    }
}

pub fn hit_test(state: &VexelState, pos: Point<f64, Logical>) -> Option<HitResult> {
    let px = pos.x.round() as i32;
    let py = pos.y.round() as i32;
    let pt = Point::from((px, py));
    let resize_margin = 6;

    for window in state.space.elements().rev() {
        let Some(loc) = state.space.element_location(window) else {
            continue;
        };
        let geo = window.geometry();
        if geo.size.w <= 0 || geo.size.h <= 0 {
            continue;
        }
        let ssd = state.window_has_ssd(window);

        if ssd {
            let layout = compute_titlebar_layout(loc, geo.size, &state.theme);
            let expanded = Rectangle::new(
                (layout.outer.loc.x - resize_margin, layout.outer.loc.y - resize_margin).into(),
                (
                    layout.outer.size.w + resize_margin * 2,
                    layout.outer.size.h + resize_margin * 2,
                )
                    .into(),
            );

            if !expanded.contains(pt) {
                continue;
            }

            // Titlebar buttons take priority over top-right resize corner
            if layout.close_btn.contains(pt) {
                return Some(HitResult::CloseButton(window.clone()));
            }
            if layout.max_btn.contains(pt) {
                return Some(HitResult::MaximizeButton(window.clone()));
            }
            if layout.min_btn.contains(pt) {
                return Some(HitResult::MinimizeButton(window.clone()));
            }

            // Edge/corner resize detection on outer frame
            let left = px <= layout.outer.loc.x + resize_margin;
            let right = px >= layout.outer.loc.x + layout.outer.size.w - resize_margin;
            let top = py <= layout.outer.loc.y + resize_margin;
            let bottom = py >= layout.outer.loc.y + layout.outer.size.h - resize_margin;
            let edges = ResizeEdges { top, bottom, left, right };
            if edges.any() {
                return Some(HitResult::Resize {
                    window: window.clone(),
                    edges,
                });
            }

            if layout.titlebar.contains(pt) {
                return Some(HitResult::Titlebar(window.clone()));
            }

            let client_rect = Rectangle::new(loc, geo.size);
            if client_rect.contains(pt) {
                return Some(HitResult::Client(window.clone()));
            }
        } else {
            let client_rect = Rectangle::new(loc, geo.size);
            if client_rect.contains(pt) {
                return Some(HitResult::Client(window.clone()));
            }
        }
    }

    None
}

fn push_solid(out: &mut Vec<VexelRenderElement>, rect: Rectangle<i32, Logical>, rgba: [f32; 4]) {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return;
    }
    let buf = SolidColorBuffer::new(rect.size, rgba);
    let elem = SolidColorRenderElement::from_buffer(
        &buf,
        rect.loc.to_physical_precise_round(1.0),
        Scale::from(1.0),
        rgba[3],
        Kind::Unspecified,
    );
    out.push(VexelRenderElement::Solid(elem));
}

fn color_or(hex: &str, fallback: [f32; 4]) -> [f32; 4] {
    parse_hex_rgba(hex).unwrap_or(fallback)
}

fn with_alpha(mut c: [f32; 4], alpha: f32) -> [f32; 4] {
    c[3] = alpha;
    c
}

/// Push SSD titlebar & focus border elements for a single window in **front-to-back** order.
pub fn push_window_chrome(
    out: &mut Vec<VexelRenderElement>,
    state: &VexelState,
    window: &Window,
    client_loc: Point<i32, Logical>,
    is_focused: bool,
) {
    let geo = window.geometry();
    if geo.size.w <= 0 || geo.size.h <= 0 {
        return;
    }

    let theme = &state.theme;
    let bw = theme.geometry.border_width.max(1) as i32;
    let border_col = if is_focused {
        color_or(&theme.colors.border_active, [0.3, 0.55, 0.96, 1.0])
    } else {
        color_or(&theme.colors.border, [0.16, 0.18, 0.23, 1.0])
    };

    if !state.window_has_ssd(window) {
        // Hybrid CSD support: still draw a crisp 1px focus border around CSD windows
        let r = Rectangle::new(client_loc, geo.size);
        push_border_frame(out, r, bw, border_col);
        return;
    }

    let layout = compute_titlebar_layout(client_loc, geo.size, theme);
    let ptr = Point::from((
        state.pointer_location.x.round() as i32,
        state.pointer_location.y.round() as i32,
    ));

    let hover_close = layout.close_btn.contains(ptr);
    let hover_max = layout.max_btn.contains(ptr);
    let hover_min = layout.min_btn.contains(ptr);

    let tb_bg = if is_focused {
        color_or(&theme.colors.titlebar, [0.09, 0.11, 0.14, 1.0])
    } else {
        color_or(&theme.colors.titlebar_inactive, [0.07, 0.08, 0.11, 1.0])
    };
    let accent = color_or(&theme.colors.accent, [0.3, 0.55, 0.96, 1.0]);
    let err_col = color_or(&theme.colors.err, [0.9, 0.35, 0.41, 1.0]);
    let divider_col = color_or(&theme.colors.border, [0.16, 0.18, 0.23, 1.0]);
    let icon_col = if is_focused {
        color_or(&theme.colors.text_primary, [0.91, 0.93, 0.96, 1.0])
    } else {
        color_or(&theme.colors.text_secondary, [0.60, 0.64, 0.71, 1.0])
    };
    let hover_bg = if theme.meta.appearance == vexel_protocol::Appearance::Light {
        [0.06, 0.09, 0.16, 0.09]
    } else {
        [1.0, 1.0, 1.0, 0.10]
    };

    // 1. Frontmost: crisp vector button glyphs
    // Close (X)
    let close_icon_col = if hover_close { [1.0, 1.0, 1.0, 1.0] } else { icon_col };
    push_close_glyph(out, layout.close_btn, close_icon_col);

    // Maximize (hollow square)
    push_max_glyph(out, layout.max_btn, icon_col);

    // Minimize (horizontal dash)
    push_min_glyph(out, layout.min_btn, icon_col);

    // 2. Button hover backgrounds
    if hover_close {
        push_solid(out, layout.close_btn, err_col);
    }
    if hover_max {
        push_solid(out, layout.max_btn, hover_bg);
    }
    if hover_min {
        push_solid(out, layout.min_btn, hover_bg);
    }

    // 3. Left accent badge pill
    let badge_col = if is_focused { accent } else { with_alpha(accent, 0.42) };
    push_solid(out, layout.accent_badge, badge_col);

    // 4. Titlebar bottom 1px divider
    push_solid(
        out,
        Rectangle::new(
            (layout.titlebar.loc.x, layout.titlebar.loc.y + layout.titlebar.size.h - 1).into(),
            (layout.titlebar.size.w, 1).into(),
        ),
        divider_col,
    );

    // 5. Titlebar background
    push_solid(out, layout.titlebar, tb_bg);

    // 6. Crisp outer 1px border around entire window (titlebar + client)
    push_border_frame(out, layout.outer, bw, border_col);
}

fn push_border_frame(
    out: &mut Vec<VexelRenderElement>,
    r: Rectangle<i32, Logical>,
    bw: i32,
    col: [f32; 4],
) {
    // Top
    push_solid(out, Rectangle::new((r.loc.x - bw, r.loc.y - bw).into(), (r.size.w + bw * 2, bw).into()), col);
    // Bottom
    push_solid(out, Rectangle::new((r.loc.x - bw, r.loc.y + r.size.h).into(), (r.size.w + bw * 2, bw).into()), col);
    // Left
    push_solid(out, Rectangle::new((r.loc.x - bw, r.loc.y).into(), (bw, r.size.h).into()), col);
    // Right
    push_solid(out, Rectangle::new((r.loc.x + r.size.w, r.loc.y).into(), (bw, r.size.h).into()), col);
}

fn push_min_glyph(out: &mut Vec<VexelRenderElement>, btn: Rectangle<i32, Logical>, col: [f32; 4]) {
    let w = 10;
    let h = 2;
    let x = btn.loc.x + (btn.size.w - w) / 2;
    let y = btn.loc.y + (btn.size.h - h) / 2 + 2;
    push_solid(out, Rectangle::new((x, y).into(), (w, h).into()), col);
}

fn push_max_glyph(out: &mut Vec<VexelRenderElement>, btn: Rectangle<i32, Logical>, col: [f32; 4]) {
    let s = 10;
    let t = 2;
    let x = btn.loc.x + (btn.size.w - s) / 2;
    let y = btn.loc.y + (btn.size.h - s) / 2;
    push_solid(out, Rectangle::new((x, y).into(), (s, t).into()), col);
    push_solid(out, Rectangle::new((x, y + s - t).into(), (s, t).into()), col);
    push_solid(out, Rectangle::new((x, y).into(), (t, s).into()), col);
    push_solid(out, Rectangle::new((x + s - t, y).into(), (t, s).into()), col);
}

fn push_close_glyph(out: &mut Vec<VexelRenderElement>, btn: Rectangle<i32, Logical>, col: [f32; 4]) {
    // 5 crisp diagonal steps forming an X (10x10px)
    let cx = btn.loc.x + btn.size.w / 2;
    let cy = btn.loc.y + btn.size.h / 2;
    for d in [-4, -2, 0, 2, 4] {
        push_solid(out, Rectangle::new((cx + d - 1, cy + d - 1).into(), (2, 2).into()), col);
        if d != 0 {
            push_solid(out, Rectangle::new((cx + d - 1, cy - d - 1).into(), (2, 2).into()), col);
        }
    }
}

/// Push Live Aero-Snap preview overlay (translucent accent fill + 2px solid accent border).
pub fn push_snap_preview(
    out: &mut Vec<VexelRenderElement>,
    state: &VexelState,
    zone: SnapZone,
) {
    let pad = 8;
    let full = state.snap_zone_outer_rect(zone);
    let preview = Rectangle::new(
        (full.loc.x + pad, full.loc.y + pad).into(),
        ((full.size.w - pad * 2).max(16), (full.size.h - pad * 2).max(16)).into(),
    );

    let accent = color_or(&state.theme.colors.accent, [0.3, 0.55, 0.96, 1.0]);
    push_border_frame(out, preview, 2, accent);
    push_solid(out, preview, with_alpha(accent, 0.18));
}
