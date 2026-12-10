use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                surface::WaylandSurfaceRenderElement,
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    desktop::Window,
    output::Output,
    render_elements,
    utils::{Logical, Point, Rectangle, Scale, Size, Transform},
};
use vexel_protocol::{SnapZone, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextStyle};

use crate::state::{parse_hex_rgba, TitleCacheKey, TitlebarTextCache, VexelState};

render_elements! {
    pub VexelRenderElement<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Memory = MemoryRenderBufferRenderElement<GlesRenderer>,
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
    pub title_area: Rectangle<i32, Logical>,
}

pub fn compute_titlebar_layout(
    client_loc: Point<i32, Logical>,
    client_size: Size<i32, Logical>,
    theme: &Theme,
) -> TitlebarLayout {
    let tb_h = theme.geometry.titlebar_height.max(26) as i32;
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

    let title_x = badge_x + badge_size + 9;
    let title_w = (min_x - 10 - title_x).max(0);
    let title_area = Rectangle::new((title_x, titlebar.loc.y).into(), (title_w, tb_h).into());

    TitlebarLayout {
        titlebar,
        outer,
        close_btn: Rectangle::new((close_x, btn_y).into(), (btn_w, btn_h).into()),
        max_btn: Rectangle::new((max_x, btn_y).into(), (btn_w, btn_h).into()),
        min_btn: Rectangle::new((min_x, btn_y).into(), (btn_w, btn_h).into()),
        accent_badge: Rectangle::new((badge_x, badge_y).into(), (badge_size, badge_size).into()),
        title_area,
    }
}

pub fn hit_test(state: &VexelState, pos: Point<f64, Logical>) -> Option<HitResult> {
    let px = pos.x.round() as i32;
    let py = pos.y.round() as i32;
    let pt = Point::from((px, py));
    let resize_margin = 6;

    for window in state.space.elements().rev() {
        if state.window_is_minimized(window) {
            continue;
        }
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

            if layout.close_btn.contains(pt) {
                return Some(HitResult::CloseButton(window.clone()));
            }
            if layout.max_btn.contains(pt) {
                return Some(HitResult::MaximizeButton(window.clone()));
            }
            if layout.min_btn.contains(pt) {
                return Some(HitResult::MinimizeButton(window.clone()));
            }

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

fn push_solid(
    out: &mut Vec<VexelRenderElement>,
    rect: Rectangle<i32, Logical>,
    rgba: [f32; 4],
    scale: Scale<f64>,
) {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return;
    }
    let buf = SolidColorBuffer::new(rect.size, rgba);
    let elem = SolidColorRenderElement::from_buffer(
        &buf,
        rect.loc.to_physical_precise_round(scale),
        scale,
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

/// Push SSD titlebar (with cached cosmic-text title!) & focus border in **front-to-back** order.
pub fn push_window_chrome(
    out: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    window: &Window,
    local_client_loc: Point<i32, Logical>,
    local_pointer: Point<f64, Logical>,
    is_focused: bool,
    scale: Scale<f64>,
) {
    let geo = window.geometry();
    if geo.size.w <= 0 || geo.size.h <= 0 {
        return;
    }

    let bw = state.theme.geometry.border_width.max(1) as i32;
    let border_col = if is_focused {
        color_or(&state.theme.colors.border_active, [0.3, 0.55, 0.96, 1.0])
    } else {
        color_or(&state.theme.colors.border, [0.16, 0.18, 0.23, 1.0])
    };

    if !state.window_has_ssd(window) {
        let r = Rectangle::new(local_client_loc, geo.size);
        push_border_frame(out, r, bw, border_col, scale);
        return;
    }

    let layout = compute_titlebar_layout(local_client_loc, geo.size, &state.theme);
    let ptr = Point::from((
        local_pointer.x.round() as i32,
        local_pointer.y.round() as i32,
    ));

    let hover_close = layout.close_btn.contains(ptr);
    let hover_max = layout.max_btn.contains(ptr);
    let hover_min = layout.min_btn.contains(ptr);

    let tb_bg = if is_focused {
        color_or(&state.theme.colors.titlebar, [0.09, 0.11, 0.14, 1.0])
    } else {
        color_or(&state.theme.colors.titlebar_inactive, [0.07, 0.08, 0.11, 1.0])
    };
    let accent = color_or(&state.theme.colors.accent, [0.3, 0.55, 0.96, 1.0]);
    let err_col = color_or(&state.theme.colors.err, [0.9, 0.35, 0.41, 1.0]);
    let divider_col = color_or(&state.theme.colors.border, [0.16, 0.18, 0.23, 1.0]);
    let icon_col = if is_focused {
        color_or(&state.theme.colors.text_primary, [0.91, 0.93, 0.96, 1.0])
    } else {
        color_or(&state.theme.colors.text_secondary, [0.60, 0.64, 0.71, 1.0])
    };
    let hover_bg = if state.theme.meta.appearance == vexel_protocol::Appearance::Light {
        [0.06, 0.09, 0.16, 0.09]
    } else {
        [1.0, 1.0, 1.0, 0.10]
    };

    // 1. Frontmost: crisp vector button glyphs
    let close_icon_col = if hover_close { [1.0, 1.0, 1.0, 1.0] } else { icon_col };
    push_close_glyph(out, layout.close_btn, close_icon_col, scale);
    push_max_glyph(out, layout.max_btn, icon_col, scale);
    push_min_glyph(out, layout.min_btn, icon_col, scale);

    // 2. Rendered window title text at full physical HiDPI pixel resolution (cached per window!)
    if layout.title_area.size.w >= 24 {
        if let Some(win_key) = VexelState::window_key(window) {
            let (raw_title, app_id) = VexelState::window_title_and_app_id(window);
            let display_title = if !raw_title.is_empty() {
                raw_title
            } else if !app_id.is_empty() {
                app_id
            } else {
                "VEXEL Window".to_string()
            };

            // Render at 2x buffer_scale so Smithay maps the full buffer cleanly to exact logical
            // title_area dimensions with crisp HiDPI supersampling at any fractional output scale!
            const BUF_SCALE: i32 = 2;
            let buf_w = (layout.title_area.size.w * BUF_SCALE).max(1) as u32;
            let buf_h = (layout.title_area.size.h * BUF_SCALE).max(1) as u32;

            let cache_key = TitleCacheKey {
                title: display_title.clone(),
                width: layout.title_area.size.w,
                height: layout.title_area.size.h,
                focused: is_focused,
                theme_id: state.theme.meta.id.clone(),
                scale_milli: (BUF_SCALE as u32) * 1000,
            };

            let needs_rebuild = state
                .title_cache
                .get(&win_key)
                .map(|c| c.key != cache_key)
                .unwrap_or(true);

            if needs_rebuild {
                if let Some(mut canvas) = Canvas::new(buf_w, buf_h) {
                    let fg_hex = if is_focused {
                        &state.theme.colors.text_primary
                    } else {
                        &state.theme.colors.text_secondary
                    };
                    let fg = Color::from_hex_or(fg_hex, Color::WHITE);
                    let font_size =
                        (state.theme.typography.base_size * 0.94 * BUF_SCALE as f32).clamp(16.0, 40.0);
                    let font_family = state.theme.typography.ui_font.clone();

                    state.text_engine.draw_text(
                        &mut canvas,
                        &display_title,
                        0,
                        0,
                        buf_w as i32,
                        buf_h as i32,
                        TextStyle {
                            font_family: Some(&font_family),
                            monospace: false,
                            size: font_size,
                            bold: is_focused,
                            color: fg,
                            align: TextAlign::Left,
                        },
                    );

                    let mem_buf = MemoryRenderBuffer::from_slice(
                        canvas.as_rgba_bytes(),
                        Fourcc::Abgr8888,
                        (buf_w as i32, buf_h as i32),
                        BUF_SCALE,
                        Transform::Normal,
                        None,
                    );
                    state.title_cache.insert(
                        win_key,
                        TitlebarTextCache {
                            key: cache_key,
                            buffer: mem_buf,
                        },
                    );
                }
            }

            if let Some(cached) = state.title_cache.get(&win_key) {
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    layout.title_area.loc.to_f64().to_physical(scale),
                    &cached.buffer,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(VexelRenderElement::Memory(elem));
                }
            }
        }
    }

    // 3. Button hover backgrounds
    if hover_close {
        push_solid(out, layout.close_btn, err_col, scale);
    }
    if hover_max {
        push_solid(out, layout.max_btn, hover_bg, scale);
    }
    if hover_min {
        push_solid(out, layout.min_btn, hover_bg, scale);
    }

    // 4. Left accent badge pill
    let badge_col = if is_focused { accent } else { with_alpha(accent, 0.42) };
    push_solid(out, layout.accent_badge, badge_col, scale);

    // 5. Titlebar bottom 1px divider
    push_solid(
        out,
        Rectangle::new(
            (layout.titlebar.loc.x, layout.titlebar.loc.y + layout.titlebar.size.h - 1).into(),
            (layout.titlebar.size.w, 1).into(),
        ),
        divider_col,
        scale,
    );

    // 6. Titlebar background
    push_solid(out, layout.titlebar, tb_bg, scale);

    // 7. Crisp outer 1px border around entire window
    push_border_frame(out, layout.outer, bw, border_col, scale);
}

fn push_border_frame(
    out: &mut Vec<VexelRenderElement>,
    r: Rectangle<i32, Logical>,
    bw: i32,
    col: [f32; 4],
    scale: Scale<f64>,
) {
    push_solid(out, Rectangle::new((r.loc.x - bw, r.loc.y - bw).into(), (r.size.w + bw * 2, bw).into()), col, scale);
    push_solid(out, Rectangle::new((r.loc.x - bw, r.loc.y + r.size.h).into(), (r.size.w + bw * 2, bw).into()), col, scale);
    push_solid(out, Rectangle::new((r.loc.x - bw, r.loc.y).into(), (bw, r.size.h).into()), col, scale);
    push_solid(out, Rectangle::new((r.loc.x + r.size.w, r.loc.y).into(), (bw, r.size.h).into()), col, scale);
}

fn push_min_glyph(out: &mut Vec<VexelRenderElement>, btn: Rectangle<i32, Logical>, col: [f32; 4], scale: Scale<f64>) {
    let w = 10;
    let h = 2;
    let x = btn.loc.x + (btn.size.w - w) / 2;
    let y = btn.loc.y + (btn.size.h - h) / 2 + 2;
    push_solid(out, Rectangle::new((x, y).into(), (w, h).into()), col, scale);
}

fn push_max_glyph(out: &mut Vec<VexelRenderElement>, btn: Rectangle<i32, Logical>, col: [f32; 4], scale: Scale<f64>) {
    let s = 10;
    let t = 2;
    let x = btn.loc.x + (btn.size.w - s) / 2;
    let y = btn.loc.y + (btn.size.h - s) / 2;
    push_solid(out, Rectangle::new((x, y).into(), (s, t).into()), col, scale);
    push_solid(out, Rectangle::new((x, y + s - t).into(), (s, t).into()), col, scale);
    push_solid(out, Rectangle::new((x, y).into(), (t, s).into()), col, scale);
    push_solid(out, Rectangle::new((x + s - t, y).into(), (t, s).into()), col, scale);
}

fn push_close_glyph(out: &mut Vec<VexelRenderElement>, btn: Rectangle<i32, Logical>, col: [f32; 4], scale: Scale<f64>) {
    let cx = btn.loc.x + btn.size.w / 2;
    let cy = btn.loc.y + btn.size.h / 2;
    for d in [-4, -2, 0, 2, 4] {
        push_solid(out, Rectangle::new((cx + d - 1, cy + d - 1).into(), (2, 2).into()), col, scale);
        if d != 0 {
            push_solid(out, Rectangle::new((cx + d - 1, cy - d - 1).into(), (2, 2).into()), col, scale);
        }
    }
}

pub fn push_snap_preview_at(
    out: &mut Vec<VexelRenderElement>,
    state: &VexelState,
    output: &Output,
    zone: SnapZone,
    origin_offset: Point<i32, Logical>,
    scale: Scale<f64>,
) {
    let pad = 8;
    let full = state.snap_zone_outer_rect_for(Some(output), zone);
    let draw_loc = full.loc - origin_offset;
    let preview = Rectangle::new(
        (draw_loc.x + pad, draw_loc.y + pad).into(),
        ((full.size.w - pad * 2).max(16), (full.size.h - pad * 2).max(16)).into(),
    );

    let accent = color_or(&state.theme.colors.accent, [0.3, 0.55, 0.96, 1.0]);
    push_border_frame(out, preview, 2, accent, scale);
    push_solid(out, preview, with_alpha(accent, 0.18), scale);
}

pub fn push_snap_preview(
    out: &mut Vec<VexelRenderElement>,
    state: &VexelState,
    output: &Output,
    zone: SnapZone,
    scale: Scale<f64>,
) {
    let out_origin = state.output_geometry_or_default(Some(output)).loc;
    push_snap_preview_at(out, state, output, zone, out_origin, scale);
}

pub fn push_monitor_seam(
    out: &mut Vec<VexelRenderElement>,
    state: &VexelState,
    x: i32,
    height: i32,
    scale: Scale<f64>,
) {
    let col = color_or(&state.theme.colors.border_active, [0.3, 0.55, 0.96, 1.0]);
    push_solid(
        out,
        Rectangle::new((x - 1, 0).into(), (2, height.max(1)).into()),
        with_alpha(col, 0.45),
        scale,
    );
}

/// Creates a crisp 2x HiDPI pointer arrow cursor buffer for DRM/KMS rendering.
pub fn build_cursor_buffer() -> MemoryRenderBuffer {
    const S: usize = 2; // 2x buffer_scale -> 18x22 logical cursor
    let w = 18 * S;
    let h = 22 * S;
    let mut canvas = Canvas::new(w as u32, h as u32).expect("cursor canvas");
    canvas.clear(Color::TRANSPARENT);

    // Classic sharp arrow cursor polygon rasterized by scanline width per row
    let rows: &[(i32, i32)] = &[
        (0, 1),
        (0, 2),
        (0, 3),
        (0, 4),
        (0, 5),
        (0, 6),
        (0, 7),
        (0, 8),
        (0, 9),
        (0, 10),
        (0, 11),
        (0, 12),
        (0, 13),
        (0, 8),
        (0, 4),
        (0, 3),
        (0, 2),
        (0, 1),
    ];
    let outline = Color::rgba(14, 17, 24, 255);
    let fill = Color::rgba(248, 250, 255, 255);

    for (ry, &(x0, x1)) in rows.iter().enumerate() {
        let y = (ry as i32) * (S as i32);
        // Dark border
        canvas.fill_rect(
            (x0 * S as i32) as f32,
            y as f32,
            ((x1 - x0 + 1) * S as i32) as f32,
            S as f32,
            outline,
        );
        // Crisp white core
        if x1 - x0 >= 2 && ry > 1 && ry + 2 < rows.len() {
            canvas.fill_rect(
                ((x0 + 1) * S as i32) as f32,
                y as f32,
                ((x1 - x0 - 1) * S as i32) as f32,
                S as f32,
                fill,
            );
        }
    }

    MemoryRenderBuffer::from_slice(
        canvas.as_rgba_bytes(),
        Fourcc::Abgr8888,
        (w as i32, h as i32),
        S as i32,
        Transform::Normal,
        None,
    )
}

pub fn push_software_cursor(
    out: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    cursor_buf: &MemoryRenderBuffer,
    local_pointer: Point<f64, Logical>,
    scale: Scale<f64>,
    use_hw_cursor_hint: bool,
) {
    let kind = if use_hw_cursor_hint {
        Kind::Cursor
    } else {
        Kind::Unspecified
    };
    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        local_pointer.to_physical(scale),
        cursor_buf,
        None,
        None,
        None,
        kind,
    ) {
        out.push(VexelRenderElement::Memory(elem));
    }
}
