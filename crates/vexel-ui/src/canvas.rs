use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::color::Color;

#[inline(always)]
fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

/// CPU-rendered 2D drawing surface backed by `tiny-skia::Pixmap`.
/// Pixel layout is premultiplied RGBA8888 (matches `Fourcc::Abgr8888` on little-endian).
pub struct Canvas {
    pixmap: Pixmap,
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        Pixmap::new(w, h).map(|pixmap| Self { pixmap })
    }

    pub fn width(&self) -> u32 {
        self.pixmap.width()
    }

    pub fn height(&self) -> u32 {
        self.pixmap.height()
    }

    pub fn clear(&mut self, color: Color) {
        self.pixmap.fill(color.to_tiny_skia());
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Color) {
        if w <= 0.0 || h <= 0.0 || color.a == 0 {
            return;
        }
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = false;
        self.pixmap
            .fill_rect(rect, &paint, Transform::identity(), None);
    }

    pub fn fill_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        if w <= 0.0 || h <= 0.0 || color.a == 0 {
            return;
        }
        if radius <= 0.5 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let Some(path) = rounded_rect_path(x, y, w, h, radius) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    /// Fills a rectangle with independent corner radii `(top_left, top_right, bottom_right, bottom_left)`.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect_corners(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r_tl: f32,
        r_tr: f32,
        r_br: f32,
        r_bl: f32,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 || color.a == 0 {
            return;
        }
        if r_tl <= 0.5 && r_tr <= 0.5 && r_br <= 0.5 && r_bl <= 0.5 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let Some(path) = rounded_rect_corners_path(x, y, w, h, r_tl, r_tr, r_br, r_bl) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_width: f32,
        color: Color,
    ) {
        if w <= 0.0 || h <= 0.0 || stroke_width <= 0.0 || color.a == 0 {
            return;
        }
        let inset = stroke_width * 0.5;
        let Some(path) = rounded_rect_path(
            x + inset,
            y + inset,
            (w - stroke_width).max(1.0),
            (h - stroke_width).max(1.0),
            (radius - inset).max(0.0),
        ) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// Draws an anti-aliased straight line segment with rounded caps.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_width: f32,
        color: Color,
    ) {
        if stroke_width <= 0.0 || color.a == 0 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        let Some(path) = pb.finish() else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width,
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// Draws an anti-aliased open polyline through `points` with round caps and joins, as one
    /// path so overlapping segments of translucent colours don't darken at the joints.
    pub fn draw_polyline_aa(&mut self, points: &[(f32, f32)], stroke_width: f32, color: Color) {
        if points.is_empty() || stroke_width <= 0.0 || color.a == 0 {
            return;
        }
        let mut pb = PathBuilder::new();
        pb.move_to(points[0].0, points[0].1);
        if points.len() == 1 {
            // A single click still leaves a dot: a zero-length segment with round caps.
            pb.line_to(points[0].0 + 0.01, points[0].1);
        }
        for &(x, y) in &points[1..] {
            pb.line_to(x, y);
        }
        let Some(path) = pb.finish() else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width,
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// Draws an anti-aliased circular arc (angles in radians, 0 = right, increasing clockwise).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_arc(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        start_angle: f32,
        sweep_angle: f32,
        stroke_width: f32,
        color: Color,
    ) {
        if radius <= 0.5 || sweep_angle.abs() < 1e-4 || stroke_width <= 0.0 || color.a == 0 {
            return;
        }
        let steps = ((sweep_angle.abs() * radius * 0.5).ceil() as usize).clamp(12, 96);
        let mut pb = PathBuilder::new();
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let a = start_angle + sweep_angle * t;
            let px = cx + radius * a.cos();
            let py = cy + radius * a.sin();
            if i == 0 {
                pb.move_to(px, py);
            } else {
                pb.line_to(px, py);
            }
        }
        let Some(path) = pb.finish() else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width,
            line_cap: tiny_skia::LineCap::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// Fills an anti-aliased annular sector (sunburst / donut wedge).
    /// Angles are in radians (`0` = right, increasing clockwise).
    #[allow(clippy::too_many_arguments)]
    pub fn fill_annular_sector(
        &mut self,
        cx: f32,
        cy: f32,
        inner_radius: f32,
        outer_radius: f32,
        start_angle: f32,
        sweep_angle: f32,
        color: Color,
    ) {
        if outer_radius <= inner_radius + 0.5 || sweep_angle.abs() < 1e-4 || color.a == 0 {
            return;
        }
        let Some(path) = annular_sector_path(
            cx,
            cy,
            inner_radius.max(0.0),
            outer_radius,
            start_angle,
            sweep_angle,
        ) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    /// Strokes the outline of an anti-aliased annular sector (sunburst / donut wedge).
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_annular_sector(
        &mut self,
        cx: f32,
        cy: f32,
        inner_radius: f32,
        outer_radius: f32,
        start_angle: f32,
        sweep_angle: f32,
        stroke_width: f32,
        color: Color,
    ) {
        if outer_radius <= inner_radius + 0.5
            || sweep_angle.abs() < 1e-4
            || stroke_width <= 0.0
            || color.a == 0
        {
            return;
        }
        let Some(path) = annular_sector_path(
            cx,
            cy,
            inner_radius.max(0.0),
            outer_radius,
            start_angle,
            sweep_angle,
        ) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color.to_tiny_skia());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width,
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// Alpha-blends a single straight-alpha pixel onto the premultiplied RGBA pixmap.
    #[inline]
    pub fn blend_pixel(&mut self, x: i32, y: i32, color: Color) {
        if x < 0 || y < 0 || color.a == 0 {
            return;
        }
        let (x, y) = (x as u32, y as u32);
        let w = self.pixmap.width();
        let h = self.pixmap.height();
        if x >= w || y >= h {
            return;
        }

        let idx = ((y * w + x) * 4) as usize;
        let data = self.pixmap.data_mut();

        let sa = color.a as u32;
        if sa == 255 {
            data[idx] = color.r;
            data[idx + 1] = color.g;
            data[idx + 2] = color.b;
            data[idx + 3] = 255;
            return;
        }

        let inv_sa = 255 - sa;
        let sr = (color.r as u32 * sa + 127) / 255;
        let sg = (color.g as u32 * sa + 127) / 255;
        let sb = (color.b as u32 * sa + 127) / 255;

        data[idx] = (sr + (data[idx] as u32 * inv_sa + 127) / 255).min(255) as u8;
        data[idx + 1] = (sg + (data[idx + 1] as u32 * inv_sa + 127) / 255).min(255) as u8;
        data[idx + 2] = (sb + (data[idx + 2] as u32 * inv_sa + 127) / 255).min(255) as u8;
        data[idx + 3] = (sa + (data[idx + 3] as u32 * inv_sa + 127) / 255).min(255) as u8;
    }

    /// Fast axis-aligned solid rectangle fill directly on the pixel buffer (zero path allocation).
    pub fn fill_rect_fast(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        if w <= 0 || h <= 0 || color.a == 0 {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let x0 = x.max(0).min(cw);
        let y0 = y.max(0).min(ch);
        let x1 = (x + w).max(0).min(cw);
        let y1 = (y + h).max(0).min(ch);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let data = self.pixmap.data_mut();
        if color.a == 255 {
            let px = [color.r, color.g, color.b, 255];
            for py in y0..y1 {
                let row = (py * cw) as usize;
                for px_x in x0..x1 {
                    let off = (row + px_x as usize) * 4;
                    data[off..off + 4].copy_from_slice(&px);
                }
            }
        } else {
            let sa = color.a as u32;
            let inv_sa = 255 - sa;
            let sr = (color.r as u32 * sa + 127) / 255;
            let sg = (color.g as u32 * sa + 127) / 255;
            let sb = (color.b as u32 * sa + 127) / 255;
            for py in y0..y1 {
                let row = (py * cw) as usize;
                for px_x in x0..x1 {
                    let off = (row + px_x as usize) * 4;
                    data[off] = (sr + (data[off] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 1] =
                        (sg + (data[off + 1] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 2] =
                        (sb + (data[off + 2] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 3] =
                        (sa + (data[off + 3] as u32 * inv_sa + 127) / 255).min(255) as u8;
                }
            }
        }
    }

    /// Fast alpha-mask glyph blit clipped strictly to `(clip_x0..clip_x1, clip_y0..clip_y1)`
    /// with all bounds clipping hoisted outside the inner loops.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_alpha_mask_clipped(
        &mut self,
        mask: &[u8],
        mw: u32,
        mh: u32,
        dst_x: i32,
        dst_y: i32,
        clip_x0: i32,
        clip_y0: i32,
        clip_x1: i32,
        clip_y1: i32,
        color: Color,
    ) {
        if mw == 0 || mh == 0 || color.a == 0 {
            return;
        }
        let Some(expected_mask) = (mw as usize).checked_mul(mh as usize) else {
            return;
        };
        if mask.len() < expected_mask {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let cx0 = clip_x0.max(0).min(cw);
        let cy0 = clip_y0.max(0).min(ch);
        let cx1 = clip_x1.max(0).min(cw);
        let cy1 = clip_y1.max(0).min(ch);
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }

        let x_start = (cx0 - dst_x).max(0);
        let y_start = (cy0 - dst_y).max(0);
        let x_end = (cx1 - dst_x).min(mw as i32);
        let y_end = (cy1 - dst_y).min(mh as i32);
        if x_start >= x_end || y_start >= y_end {
            return;
        }

        let data = self.pixmap.data_mut();
        let base_a = color.a as u32;
        let cr = color.r as u32;
        let cg = color.g as u32;
        let cb = color.b as u32;
        let mw_usize = mw as usize;
        let cw_usize = cw as usize;

        for gy in y_start..y_end {
            let py = (dst_y + gy) as usize;
            let row_dst = py * cw_usize;
            let row_src = (gy as usize) * mw_usize;
            for gx in x_start..x_end {
                let cov = mask[row_src + gx as usize] as u32;
                if cov == 0 {
                    continue;
                }
                let sa = if base_a == 255 {
                    cov
                } else {
                    div255(cov * base_a)
                };
                if sa == 0 {
                    continue;
                }
                let off = (row_dst + (dst_x + gx) as usize) * 4;
                if sa == 255 {
                    data[off] = color.r;
                    data[off + 1] = color.g;
                    data[off + 2] = color.b;
                    data[off + 3] = 255;
                } else {
                    let inv_sa = 255 - sa;
                    let sr = div255(cr * sa);
                    let sg = div255(cg * sa);
                    let sb = div255(cb * sa);
                    data[off] = (sr + div255(data[off] as u32 * inv_sa)).min(255) as u8;
                    data[off + 1] = (sg + div255(data[off + 1] as u32 * inv_sa)).min(255) as u8;
                    data[off + 2] = (sb + div255(data[off + 2] as u32 * inv_sa)).min(255) as u8;
                    data[off + 3] = (sa + div255(data[off + 3] as u32 * inv_sa)).min(255) as u8;
                }
            }
        }
    }

    /// Blits a straight-alpha RGBA image 1:1 (colour glyphs) inside a clip rect,
    /// scaled by `opacity` (0–255), onto the premultiplied RGBA buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_rgba_clipped(
        &mut self,
        rgba: &[u8],
        w: u32,
        h: u32,
        dst_x: i32,
        dst_y: i32,
        clip_x0: i32,
        clip_y0: i32,
        clip_x1: i32,
        clip_y1: i32,
        opacity: u8,
    ) {
        if w == 0 || h == 0 || opacity == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let x0 = clip_x0.max(0).max(dst_x);
        let y0 = clip_y0.max(0).max(dst_y);
        let x1 = clip_x1.min(cw).min(dst_x + w as i32);
        let y1 = clip_y1.min(ch).min(dst_y + h as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let data = self.pixmap.data_mut();
        let op = opacity as u32;
        for py in y0..y1 {
            for px in x0..x1 {
                let si = (((py - dst_y) as usize) * w as usize + (px - dst_x) as usize) * 4;
                let mut sa = rgba[si + 3] as u32;
                if op != 255 {
                    sa = div255(sa * op);
                }
                if sa == 0 {
                    continue;
                }
                let di = ((py as usize) * cw as usize + px as usize) * 4;
                let inv = 255 - sa;
                for c in 0..3 {
                    let s = div255(rgba[si + c] as u32 * sa);
                    data[di + c] = (s + div255(data[di + c] as u32 * inv)).min(255) as u8;
                }
                data[di + 3] = (sa + div255(data[di + 3] as u32 * inv)).min(255) as u8;
            }
        }
    }

    /// Fast alpha-mask glyph blit directly onto the premultiplied RGBA buffer.
    pub fn blit_alpha_mask(
        &mut self,
        mask: &[u8],
        mw: u32,
        mh: u32,
        dst_x: i32,
        dst_y: i32,
        color: Color,
    ) {
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        self.blit_alpha_mask_clipped(mask, mw, mh, dst_x, dst_y, 0, 0, cw, ch, color);
    }

    /// Blits a straight-alpha RGBA image scaled cleanly into `(dst_x, dst_y, dst_w, dst_h)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_scaled(
        &mut self,
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        dst_x: i32,
        dst_y: i32,
        dst_w: i32,
        dst_h: i32,
    ) {
        if src_w == 0 || src_h == 0 || dst_w <= 0 || dst_h <= 0 {
            return;
        }
        let Some(expected) = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        if src_rgba.len() < expected {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let dx_start = (-dst_x).max(0).min(dst_w);
        let dy_start = (-dst_y).max(0).min(dst_h);
        let dx_end = (cw - dst_x).clamp(0, dst_w);
        let dy_end = (ch - dst_y).clamp(0, dst_h);
        if dx_start >= dx_end || dy_start >= dy_end {
            return;
        }
        for dy in dy_start..dy_end {
            let sy = ((dy as u64 * src_h as u64) / dst_h as u64).min(src_h as u64 - 1) as usize;
            for dx in dx_start..dx_end {
                let sx = ((dx as u64 * src_w as u64) / dst_w as u64).min(src_w as u64 - 1) as usize;
                let off = (sy * src_w as usize + sx) * 4;
                let a = src_rgba[off + 3];
                if a > 0 {
                    self.blend_pixel(
                        dst_x + dx,
                        dst_y + dy,
                        Color::rgba(src_rgba[off], src_rgba[off + 1], src_rgba[off + 2], a),
                    );
                }
            }
        }
    }

    /// Blits a straight-alpha RGBA image with premultiplied-alpha area-box downsampling
    /// (and premultiplied bilinear interpolation when upscaling) for crisp UI/tray icons.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_scaled_smooth(
        &mut self,
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        dst_x: i32,
        dst_y: i32,
        dst_w: i32,
        dst_h: i32,
    ) {
        if src_w == 0 || src_h == 0 || dst_w <= 0 || dst_h <= 0 {
            return;
        }
        let sw = src_w as usize;
        let sh = src_h as usize;
        let Some(expected) = sw.checked_mul(sh).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        if src_rgba.len() < expected {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let dx_start = (-dst_x).max(0).min(dst_w);
        let dy_start = (-dst_y).max(0).min(dst_h);
        let dx_end = (cw - dst_x).clamp(0, dst_w);
        let dy_end = (ch - dst_y).clamp(0, dst_h);
        if dx_start >= dx_end || dy_start >= dy_end {
            return;
        }

        let downscale = (dst_w as u32) < src_w || (dst_h as u32) < src_h;
        let sw_f = src_w as f32;
        let sh_f = src_h as f32;
        let dw_f = dst_w as f32;
        let dh_f = dst_h as f32;

        if downscale {
            for dy in dy_start..dy_end {
                let fy0 = (dy as f32) * sh_f / dh_f;
                let fy1 = ((dy + 1) as f32) * sh_f / dh_f;
                let y_start = (fy0.floor() as usize).min(sh - 1);
                let y_end = (fy1.ceil() as usize).clamp(y_start + 1, sh);

                for dx in dx_start..dx_end {
                    let fx0 = (dx as f32) * sw_f / dw_f;
                    let fx1 = ((dx + 1) as f32) * sw_f / dw_f;
                    let x_start = (fx0.floor() as usize).min(sw - 1);
                    let x_end = (fx1.ceil() as usize).clamp(x_start + 1, sw);

                    let mut acc_r = 0.0f32;
                    let mut acc_g = 0.0f32;
                    let mut acc_b = 0.0f32;
                    let mut acc_a = 0.0f32;
                    let mut acc_w = 0.0f32;

                    for sy in y_start..y_end {
                        let wy = ((sy + 1) as f32).min(fy1) - (sy as f32).max(fy0);
                        if wy <= 0.0 {
                            continue;
                        }
                        let row = sy * sw;
                        for sx in x_start..x_end {
                            let wx = ((sx + 1) as f32).min(fx1) - (sx as f32).max(fx0);
                            if wx <= 0.0 {
                                continue;
                            }
                            let w = wx * wy;
                            let off = (row + sx) * 4;
                            let af = src_rgba[off + 3] as f32 / 255.0;
                            let aw = af * w;
                            acc_r += src_rgba[off] as f32 * aw;
                            acc_g += src_rgba[off + 1] as f32 * aw;
                            acc_b += src_rgba[off + 2] as f32 * aw;
                            acc_a += aw;
                            acc_w += w;
                        }
                    }

                    if acc_w > 0.0 && acc_a > 0.0 {
                        let out_a = ((acc_a / acc_w).clamp(0.0, 1.0) * 255.0).round() as u8;
                        if out_a > 0 {
                            let out_r = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                            let out_g = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                            let out_b = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                            self.blend_pixel(
                                dst_x + dx,
                                dst_y + dy,
                                Color::rgba(out_r, out_g, out_b, out_a),
                            );
                        }
                    }
                }
            }
        } else {
            for dy in dy_start..dy_end {
                let fy = ((dy as f32 + 0.5) * sh_f / dh_f - 0.5).clamp(0.0, (sh - 1) as f32);
                let y0 = fy.floor() as usize;
                let y1 = (y0 + 1).min(sh - 1);
                let ty = fy - y0 as f32;
                let ity = 1.0 - ty;

                for dx in dx_start..dx_end {
                    let fx = ((dx as f32 + 0.5) * sw_f / dw_f - 0.5).clamp(0.0, (sw - 1) as f32);
                    let x0 = fx.floor() as usize;
                    let x1 = (x0 + 1).min(sw - 1);
                    let tx = fx - x0 as f32;
                    let itx = 1.0 - tx;

                    let samples = [
                        ((y0 * sw + x0) * 4, itx * ity),
                        ((y0 * sw + x1) * 4, tx * ity),
                        ((y1 * sw + x0) * 4, itx * ty),
                        ((y1 * sw + x1) * 4, tx * ty),
                    ];
                    let mut acc_r = 0.0f32;
                    let mut acc_g = 0.0f32;
                    let mut acc_b = 0.0f32;
                    let mut acc_a = 0.0f32;
                    for (off, w) in samples {
                        let af = src_rgba[off + 3] as f32 / 255.0;
                        let aw = af * w;
                        acc_r += src_rgba[off] as f32 * aw;
                        acc_g += src_rgba[off + 1] as f32 * aw;
                        acc_b += src_rgba[off + 2] as f32 * aw;
                        acc_a += aw;
                    }
                    if acc_a > 0.0 {
                        let out_a = (acc_a.clamp(0.0, 1.0) * 255.0).round() as u8;
                        if out_a > 0 {
                            let out_r = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                            let out_g = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                            let out_b = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                            self.blend_pixel(
                                dst_x + dx,
                                dst_y + dy,
                                Color::rgba(out_r, out_g, out_b, out_a),
                            );
                        }
                    }
                }
            }
        }
    }

    /// High-performance rounded-corner RGBA thumbnail blitter with fixed-point bilinear filtering
    /// and anti-aliased corner rounding. Interior pixels skip corner SDF math completely.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_rounded(
        &mut self,
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        dst_x: i32,
        dst_y: i32,
        dst_w: i32,
        dst_h: i32,
        radius: f32,
    ) {
        if src_w == 0 || src_h == 0 || dst_w <= 0 || dst_h <= 0 {
            return;
        }
        let sw = src_w as usize;
        let sh = src_h as usize;
        let Some(expected) = sw.checked_mul(sh).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        if src_rgba.len() < expected {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let x0 = dst_x.max(0).min(cw);
        let y0 = dst_y.max(0).min(ch);
        let x1 = (dst_x + dst_w).max(0).min(cw);
        let y1 = (dst_y + dst_h).max(0).min(ch);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let r = radius.clamp(0.0, (dst_w.min(dst_h) as f32) * 0.5).max(0.0);
        let r_ceil = r.ceil() as i32;
        let dw_f = dst_w as f32;
        let dh_f = dst_h as f32;
        let sw_max = (src_w - 1) as i32;
        let sh_max = (src_h - 1) as i32;
        let sw_f = src_w as f32;
        let sh_f = src_h as f32;
        let exact_1to1 = src_w as i32 == dst_w && src_h as i32 == dst_h;
        let cw_usize = cw as usize;
        let data = self.pixmap.data_mut();

        for py in y0..y1 {
            let dy = py - dst_y;
            let in_corner_y = r > 0.5 && (dy < r_ceil || dy >= dst_h - r_ceil);
            let row_dst = (py as usize) * cw_usize;

            // Precompute vertical sampling coordinates
            let (sy0, sy1, wy, iwy) = if exact_1to1 {
                let s = (dy as usize).min(sh - 1);
                (s, s, 0u32, 256u32)
            } else {
                let fy = ((dy as f32 + 0.5) * sh_f / dh_f - 0.5).clamp(0.0, sh_max as f32);
                let y0i = fy.floor() as i32;
                let y1i = (y0i + 1).min(sh_max);
                let wy = ((fy - y0i as f32).clamp(0.0, 1.0) * 256.0) as u32;
                (y0i as usize, y1i as usize, wy, 256 - wy)
            };
            let row0 = sy0 * sw;
            let row1 = sy1 * sw;

            for px in x0..x1 {
                let dx = px - dst_x;
                let corner_cov: u32 = if in_corner_y && (dx < r_ceil || dx >= dst_w - r_ceil) {
                    let cx = if dx < r_ceil { r } else { dw_f - r };
                    let cy = if dy < r_ceil { r } else { dh_f - r };
                    let ddx = (dx as f32 + 0.5) - cx;
                    let ddy = (dy as f32 + 0.5) - cy;
                    let dist = (ddx * ddx + ddy * ddy).sqrt();
                    let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
                    (cov * 255.0).round() as u32
                } else {
                    255
                };
                if corner_cov == 0 {
                    continue;
                }

                let (sr, sg, sb, sa_raw) = if exact_1to1 {
                    let off = (row0 + (dx as usize).min(sw - 1)) * 4;
                    (
                        src_rgba[off] as u32,
                        src_rgba[off + 1] as u32,
                        src_rgba[off + 2] as u32,
                        src_rgba[off + 3] as u32,
                    )
                } else {
                    let fx = ((dx as f32 + 0.5) * sw_f / dw_f - 0.5).clamp(0.0, sw_max as f32);
                    let x0i = fx.floor() as i32;
                    let x1i = (x0i + 1).min(sw_max);
                    let wx = ((fx - x0i as f32).clamp(0.0, 1.0) * 256.0) as u32;
                    let iwx = 256 - wx;

                    let o00 = (row0 + x0i as usize) * 4;
                    let o10 = (row0 + x1i as usize) * 4;
                    let o01 = (row1 + x0i as usize) * 4;
                    let o11 = (row1 + x1i as usize) * 4;

                    let w00 = iwx * iwy;
                    let w10 = wx * iwy;
                    let w01 = iwx * wy;
                    let w11 = wx * wy;

                    let a00 = src_rgba[o00 + 3] as u32;
                    let a10 = src_rgba[o10 + 3] as u32;
                    let a01 = src_rgba[o01 + 3] as u32;
                    let a11 = src_rgba[o11 + 3] as u32;
                    if (a00 & a10 & a01 & a11) == 255 {
                        (
                            (src_rgba[o00] as u32 * w00
                                + src_rgba[o10] as u32 * w10
                                + src_rgba[o01] as u32 * w01
                                + src_rgba[o11] as u32 * w11)
                                >> 16,
                            (src_rgba[o00 + 1] as u32 * w00
                                + src_rgba[o10 + 1] as u32 * w10
                                + src_rgba[o01 + 1] as u32 * w01
                                + src_rgba[o11 + 1] as u32 * w11)
                                >> 16,
                            (src_rgba[o00 + 2] as u32 * w00
                                + src_rgba[o10 + 2] as u32 * w10
                                + src_rgba[o01 + 2] as u32 * w01
                                + src_rgba[o11 + 2] as u32 * w11)
                                >> 16,
                            255,
                        )
                    } else {
                        // Alpha-weighted interpolation prevents dark halos around transparent edges
                        let aw00 = a00 * w00;
                        let aw10 = a10 * w10;
                        let aw01 = a01 * w01;
                        let aw11 = a11 * w11;
                        let sum_aw = aw00 + aw10 + aw01 + aw11;
                        if sum_aw == 0 {
                            (0, 0, 0, 0)
                        } else {
                            let r = (src_rgba[o00] as u64 * aw00 as u64
                                + src_rgba[o10] as u64 * aw10 as u64
                                + src_rgba[o01] as u64 * aw01 as u64
                                + src_rgba[o11] as u64 * aw11 as u64)
                                / sum_aw as u64;
                            let g = (src_rgba[o00 + 1] as u64 * aw00 as u64
                                + src_rgba[o10 + 1] as u64 * aw10 as u64
                                + src_rgba[o01 + 1] as u64 * aw01 as u64
                                + src_rgba[o11 + 1] as u64 * aw11 as u64)
                                / sum_aw as u64;
                            let b = (src_rgba[o00 + 2] as u64 * aw00 as u64
                                + src_rgba[o10 + 2] as u64 * aw10 as u64
                                + src_rgba[o01 + 2] as u64 * aw01 as u64
                                + src_rgba[o11 + 2] as u64 * aw11 as u64)
                                / sum_aw as u64;
                            (r as u32, g as u32, b as u32, sum_aw >> 16)
                        }
                    }
                };

                let sa = if corner_cov == 255 {
                    sa_raw
                } else {
                    (sa_raw * corner_cov + 127) / 255
                };
                if sa == 0 {
                    continue;
                }
                let doff = (row_dst + px as usize) * 4;
                if sa == 255 {
                    data[doff] = sr as u8;
                    data[doff + 1] = sg as u8;
                    data[doff + 2] = sb as u8;
                    data[doff + 3] = 255;
                } else {
                    let inv = 255 - sa;
                    let pr = (sr * sa + 127) / 255;
                    let pg = (sg * sa + 127) / 255;
                    let pb = (sb * sa + 127) / 255;
                    data[doff] = (pr + (data[doff] as u32 * inv + 127) / 255).min(255) as u8;
                    data[doff + 1] =
                        (pg + (data[doff + 1] as u32 * inv + 127) / 255).min(255) as u8;
                    data[doff + 2] =
                        (pb + (data[doff + 2] as u32 * inv + 127) / 255).min(255) as u8;
                    data[doff + 3] =
                        (sa + (data[doff + 3] as u32 * inv + 127) / 255).min(255) as u8;
                }
            }
        }
    }

    /// High-performance zoomed & panned RGBA image viewport blitter with bilinear filtering
    /// (crisp nearest-neighbor at >= 4x zoom, the average of all covered source pixels below
    /// 0.5x) + subtle checkerboard for transparency.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_rgba_viewport(
        &mut self,
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        vp_x: i32,
        vp_y: i32,
        vp_w: i32,
        vp_h: i32,
        img_origin_x: f64,
        img_origin_y: f64,
        zoom: f64,
        checker_a: Color,
        checker_b: Color,
    ) {
        if src_w == 0 || src_h == 0 || vp_w <= 0 || vp_h <= 0 || zoom <= 0.001 {
            return;
        }
        let Some(expected) = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        if src_rgba.len() < expected {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;

        let dst_x0 = (img_origin_x.floor() as i32).max(vp_x).max(0);
        let dst_y0 = (img_origin_y.floor() as i32).max(vp_y).max(0);
        let dst_x1 = ((img_origin_x + src_w as f64 * zoom).ceil() as i32)
            .min(vp_x + vp_w)
            .min(cw);
        let dst_y1 = ((img_origin_y + src_h as f64 * zoom).ceil() as i32)
            .min(vp_y + vp_h)
            .min(ch);

        if dst_x0 >= dst_x1 || dst_y0 >= dst_y1 {
            return;
        }

        let inv_zoom = 1.0 / zoom;
        let sw_max = (src_w - 1) as i32;
        let sh_max = (src_h - 1) as i32;
        let sw_usize = src_w as usize;
        let bilinear = zoom < 4.0;
        let data = self.pixmap.data_mut();

        if zoom < 0.5 {
            // Each target pixel covers more than the 2x2 source pixels bilinear filtering
            // looks at: fine lines and text would break up.
            let cols: Vec<SourceSpan> = (dst_x0..dst_x1)
                .map(|px| SourceSpan::new(px, img_origin_x, inv_zoom, src_w))
                .collect();
            let row_len = cw as usize * 4;
            let rows = &mut data[dst_y0 as usize * row_len..dst_y1 as usize * row_len];
            let src_px = (cols.len() as f64 * inv_zoom) * ((dst_y1 - dst_y0) as f64 * inv_zoom);
            let threads = if src_px < 2_000_000.0 {
                1
            } else {
                std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
            };
            let band = ((dst_y1 - dst_y0) as usize).div_ceil(threads);
            let draw_band = |first: usize, rows: &mut [u8]| {
                let mut sums = vec![[0.0f32; 4]; cols.len()];
                for (i, row) in rows.chunks_exact_mut(row_len).enumerate() {
                    let py = dst_y0 + (first + i) as i32;
                    let span = SourceSpan::new(py, img_origin_y, inv_zoom, src_h);
                    average_source_rows(src_rgba, sw_usize, &span, &cols, &mut sums);
                    let dst = &mut row[dst_x0 as usize * 4..dst_x1 as usize * 4];
                    for (n, (out, sum)) in
                        dst.as_chunks_mut::<4>().0.iter_mut().zip(&sums).enumerate()
                    {
                        let px = dst_x0 + n as i32;
                        let bg = if (((px >> 4) ^ (py >> 4)) & 1) == 0 {
                            checker_a
                        } else {
                            checker_b
                        };
                        // Colours are weighted by alpha, which is a share of 1 here.
                        let rest = (1.0 - sum[3]).max(0.0);
                        out[0] = (sum[0] + bg.r as f32 * rest + 0.5) as u8;
                        out[1] = (sum[1] + bg.g as f32 * rest + 0.5) as u8;
                        out[2] = (sum[2] + bg.b as f32 * rest + 0.5) as u8;
                        out[3] = 255;
                    }
                }
            };
            std::thread::scope(|scope| {
                let mut bands = rows.chunks_mut(band * row_len).enumerate();
                let own = bands.next();
                for (n, rows) in bands {
                    let draw_band = &draw_band;
                    scope.spawn(move || draw_band(n * band, rows));
                }
                if let Some((_, rows)) = own {
                    draw_band(0, rows);
                }
            });
            return;
        }

        for py in dst_y0..dst_y1 {
            let fy = ((py as f64 + 0.5) - img_origin_y) * inv_zoom - 0.5;
            let row_dst = (py * cw) as usize;

            if !bilinear {
                let sy = (fy.round() as i32).clamp(0, sh_max) as usize;
                let row_src = sy * sw_usize;
                for px in dst_x0..dst_x1 {
                    let fx = ((px as f64 + 0.5) - img_origin_x) * inv_zoom - 0.5;
                    let sx = (fx.round() as i32).clamp(0, sw_max) as usize;
                    let soff = (row_src + sx) * 4;
                    let r = src_rgba[soff];
                    let g = src_rgba[soff + 1];
                    let b = src_rgba[soff + 2];
                    let a = src_rgba[soff + 3];
                    let doff = (row_dst + px as usize) * 4;
                    if a == 255 {
                        data[doff] = r;
                        data[doff + 1] = g;
                        data[doff + 2] = b;
                        data[doff + 3] = 255;
                    } else {
                        let bg = if (((px >> 4) ^ (py >> 4)) & 1) == 0 {
                            checker_a
                        } else {
                            checker_b
                        };
                        let sa = a as u32;
                        let inv = 255 - sa;
                        data[doff] = ((r as u32 * sa + bg.r as u32 * inv + 127) / 255) as u8;
                        data[doff + 1] = ((g as u32 * sa + bg.g as u32 * inv + 127) / 255) as u8;
                        data[doff + 2] = ((b as u32 * sa + bg.b as u32 * inv + 127) / 255) as u8;
                        data[doff + 3] = 255;
                    }
                }
            } else {
                let y0i = (fy.floor() as i32).clamp(0, sh_max);
                let y1i = (y0i + 1).min(sh_max);
                let wy = ((fy - y0i as f64).clamp(0.0, 1.0) * 256.0) as u32;
                let iwy = 256 - wy;
                let row0 = (y0i as usize) * sw_usize;
                let row1 = (y1i as usize) * sw_usize;

                for px in dst_x0..dst_x1 {
                    let fx = ((px as f64 + 0.5) - img_origin_x) * inv_zoom - 0.5;
                    let x0i = (fx.floor() as i32).clamp(0, sw_max);
                    let x1i = (x0i + 1).min(sw_max);
                    let wx = ((fx - x0i as f64).clamp(0.0, 1.0) * 256.0) as u32;
                    let iwx = 256 - wx;

                    let o00 = (row0 + x0i as usize) * 4;
                    let o10 = (row0 + x1i as usize) * 4;
                    let o01 = (row1 + x0i as usize) * 4;
                    let o11 = (row1 + x1i as usize) * 4;

                    let w00 = iwx * iwy;
                    let w10 = wx * iwy;
                    let w01 = iwx * wy;
                    let w11 = wx * wy;

                    let a00 = src_rgba[o00 + 3] as u32;
                    let a10 = src_rgba[o10 + 3] as u32;
                    let a01 = src_rgba[o01 + 3] as u32;
                    let a11 = src_rgba[o11 + 3] as u32;
                    let (r, g, b, a) = if (a00 & a10 & a01 & a11) == 255 {
                        (
                            ((src_rgba[o00] as u32 * w00
                                + src_rgba[o10] as u32 * w10
                                + src_rgba[o01] as u32 * w01
                                + src_rgba[o11] as u32 * w11)
                                >> 16) as u8,
                            ((src_rgba[o00 + 1] as u32 * w00
                                + src_rgba[o10 + 1] as u32 * w10
                                + src_rgba[o01 + 1] as u32 * w01
                                + src_rgba[o11 + 1] as u32 * w11)
                                >> 16) as u8,
                            ((src_rgba[o00 + 2] as u32 * w00
                                + src_rgba[o10 + 2] as u32 * w10
                                + src_rgba[o01 + 2] as u32 * w01
                                + src_rgba[o11 + 2] as u32 * w11)
                                >> 16) as u8,
                            255u8,
                        )
                    } else {
                        let aw00 = a00 * w00;
                        let aw10 = a10 * w10;
                        let aw01 = a01 * w01;
                        let aw11 = a11 * w11;
                        let sum_aw = aw00 + aw10 + aw01 + aw11;
                        if sum_aw == 0 {
                            (0, 0, 0, 0)
                        } else {
                            let rr = (src_rgba[o00] as u64 * aw00 as u64
                                + src_rgba[o10] as u64 * aw10 as u64
                                + src_rgba[o01] as u64 * aw01 as u64
                                + src_rgba[o11] as u64 * aw11 as u64)
                                / sum_aw as u64;
                            let gg = (src_rgba[o00 + 1] as u64 * aw00 as u64
                                + src_rgba[o10 + 1] as u64 * aw10 as u64
                                + src_rgba[o01 + 1] as u64 * aw01 as u64
                                + src_rgba[o11 + 1] as u64 * aw11 as u64)
                                / sum_aw as u64;
                            let bb = (src_rgba[o00 + 2] as u64 * aw00 as u64
                                + src_rgba[o10 + 2] as u64 * aw10 as u64
                                + src_rgba[o01 + 2] as u64 * aw01 as u64
                                + src_rgba[o11 + 2] as u64 * aw11 as u64)
                                / sum_aw as u64;
                            (rr as u8, gg as u8, bb as u8, (sum_aw >> 16) as u8)
                        }
                    };

                    let doff = (row_dst + px as usize) * 4;
                    if a == 255 {
                        data[doff] = r;
                        data[doff + 1] = g;
                        data[doff + 2] = b;
                        data[doff + 3] = 255;
                    } else {
                        let bg = if (((px >> 4) ^ (py >> 4)) & 1) == 0 {
                            checker_a
                        } else {
                            checker_b
                        };
                        let sa = a as u32;
                        let inv = 255 - sa;
                        data[doff] = ((r as u32 * sa + bg.r as u32 * inv + 127) / 255) as u8;
                        data[doff + 1] = ((g as u32 * sa + bg.g as u32 * inv + 127) / 255) as u8;
                        data[doff + 2] = ((b as u32 * sa + bg.b as u32 * inv + 127) / 255) as u8;
                        data[doff + 3] = 255;
                    }
                }
            }
        }
    }

    /// Premultiplied RGBA bytes (`Fourcc::Abgr8888` on little-endian).
    pub fn as_rgba_bytes(&self) -> &[u8] {
        self.pixmap.data()
    }

    /// Mutable access to premultiplied RGBA bytes for fast procedural fills.
    pub fn as_rgba_bytes_mut(&mut self) -> &mut [u8] {
        self.pixmap.data_mut()
    }

    /// Produces a fast, smooth Gaussian-approximated blurred downscale (`1/4` resolution, 3-pass
    /// O(N) sliding-window separable box blur) suitable for Frosted Fluent acrylic glass backdrops.
    pub fn blur_downsampled(&self, radius: u32) -> Option<Canvas> {
        let sw = self.width() as usize;
        let sh = self.height() as usize;
        if sw == 0 || sh == 0 {
            return None;
        }
        let dw = (sw / 4).max(1);
        let dh = (sh / 4).max(1);
        let mut out = Canvas::new(dw as u32, dh as u32)?;

        // Fast 4x4 box downsample into out
        let src = self.as_rgba_bytes();
        let dst = out.as_rgba_bytes_mut();
        for y in 0..dh {
            let sy0 = (y * 4).min(sh - 1);
            let sy1 = (sy0 + 4).min(sh);
            for x in 0..dw {
                let sx0 = (x * 4).min(sw - 1);
                let sx1 = (sx0 + 4).min(sw);
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut count = 0u32;
                for sy in sy0..sy1 {
                    let row = sy * sw;
                    for sx in sx0..sx1 {
                        let off = (row + sx) * 4;
                        r += src[off] as u32;
                        g += src[off + 1] as u32;
                        b += src[off + 2] as u32;
                        count += 1;
                    }
                }
                let doff = (y * dw + x) * 4;
                if let Some(rc) = r.checked_div(count) {
                    dst[doff] = rc as u8;
                    dst[doff + 1] = (g / count) as u8;
                    dst[doff + 2] = (b / count) as u8;
                    dst[doff + 3] = 255;
                }
            }
        }

        let r = ((radius / 4).clamp(1, 24)) as usize;
        let mut tmp = vec![0u8; dw * dh * 4];
        let win = (2 * r + 1) as u32;
        // Precomputed 16-bit fixed-point reciprocal avoids per-pixel integer division
        let inv_win = ((1u64 << 16) + (win as u64 / 2)) / (win as u64);
        let mut acc_r = vec![0u32; dw];
        let mut acc_g = vec![0u32; dw];
        let mut acc_b = vec![0u32; dw];

        // 3 separable passes approximate a true Gaussian kernel cleanly in O(N) (all row-major for L1 locality!)
        for _ in 0..3 {
            let cur = out.as_rgba_bytes();
            // Horizontal pass -> tmp
            for y in 0..dh {
                let row = y * dw;
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                for dx in -(r as isize)..=(r as isize) {
                    let sx = dx.clamp(0, (dw - 1) as isize) as usize;
                    let off = (row + sx) * 4;
                    sr += cur[off] as u32;
                    sg += cur[off + 1] as u32;
                    sb += cur[off + 2] as u32;
                }
                for x in 0..dw {
                    let doff = (row + x) * 4;
                    tmp[doff] = ((sr as u64 * inv_win) >> 16).min(255) as u8;
                    tmp[doff + 1] = ((sg as u64 * inv_win) >> 16).min(255) as u8;
                    tmp[doff + 2] = ((sb as u64 * inv_win) >> 16).min(255) as u8;
                    tmp[doff + 3] = 255;

                    let sub_x = x.saturating_sub(r);
                    let add_x = (x + r + 1).min(dw - 1);
                    let sub_off = (row + sub_x) * 4;
                    let add_off = (row + add_x) * 4;
                    sr = sr + cur[add_off] as u32 - cur[sub_off] as u32;
                    sg = sg + cur[add_off + 1] as u32 - cur[sub_off + 1] as u32;
                    sb = sb + cur[add_off + 2] as u32 - cur[sub_off + 2] as u32;
                }
            }

            // Row-major Vertical pass -> out (contiguous memory access, no column-stride L1 thrashing!)
            acc_r.fill(0);
            acc_g.fill(0);
            acc_b.fill(0);
            for dy in -(r as isize)..=(r as isize) {
                let sy = dy.clamp(0, (dh - 1) as isize) as usize;
                let row = sy * dw;
                for x in 0..dw {
                    let off = (row + x) * 4;
                    acc_r[x] += tmp[off] as u32;
                    acc_g[x] += tmp[off + 1] as u32;
                    acc_b[x] += tmp[off + 2] as u32;
                }
            }
            let cur_mut = out.as_rgba_bytes_mut();
            for y in 0..dh {
                let row = y * dw;
                let sub_row = y.saturating_sub(r) * dw;
                let add_row = (y + r + 1).min(dh - 1) * dw;
                for x in 0..dw {
                    let doff = (row + x) * 4;
                    cur_mut[doff] = ((acc_r[x] as u64 * inv_win) >> 16).min(255) as u8;
                    cur_mut[doff + 1] = ((acc_g[x] as u64 * inv_win) >> 16).min(255) as u8;
                    cur_mut[doff + 2] = ((acc_b[x] as u64 * inv_win) >> 16).min(255) as u8;
                    cur_mut[doff + 3] = 255;

                    let sub_off = (sub_row + x) * 4;
                    let add_off = (add_row + x) * 4;
                    acc_r[x] = acc_r[x] + tmp[add_off] as u32 - tmp[sub_off] as u32;
                    acc_g[x] = acc_g[x] + tmp[add_off + 1] as u32 - tmp[sub_off + 1] as u32;
                    acc_b[x] = acc_b[x] + tmp[add_off + 2] as u32 - tmp[sub_off + 2] as u32;
                }
            }
        }

        Some(out)
    }

    /// Samples a normalized sub-rectangle `[u0..u1, v0..v1]` from a pre-blurred backdrop canvas
    /// with bilinear interpolation, blends `tint` over it, and writes it into `self` with optional
    /// rounded top corners (or all-around rounded corners when `round_bottom` is true).
    #[allow(clippy::too_many_arguments)]
    pub fn fill_frosted_backdrop(
        &mut self,
        backdrop: &Canvas,
        u0: f32,
        v0: f32,
        u1: f32,
        v1: f32,
        tint: Color,
        radius: f32,
        round_bottom: bool,
    ) {
        let dw = self.width() as usize;
        let dh = self.height() as usize;
        let sw = backdrop.width() as usize;
        let sh = backdrop.height() as usize;
        if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
            return;
        }
        let src = backdrop.as_rgba_bytes();
        let dst = self.as_rgba_bytes_mut();
        let ta = (tint.a as f32) / 255.0;
        let inv_ta = 1.0 - ta;
        let tr = tint.r as f32 * ta;
        let tg = tint.g as f32 * ta;
        let tb = tint.b as f32 * ta;
        let r_clamped = radius.max(0.0).min((dw.min(dh) as f32) * 0.5);

        let inv_dw = if dw > 1 { 1.0 / (dw - 1) as f32 } else { 0.0 };
        let inv_dh = if dh > 1 { 1.0 / (dh - 1) as f32 } else { 0.0 };
        let sw_max_f = sw.saturating_sub(1) as f32;
        let sh_max_f = sh.saturating_sub(1) as f32;
        let dw_f = dw as f32;
        let dh_f = dh as f32;

        for y in 0..dh {
            let fy = y as f32 * inv_dh;
            let sv = (v0 + (v1 - v0) * fy).clamp(0.0, 1.0) * sh_max_f;
            let sy0 = (sv.floor() as usize).min(sh - 1);
            let sy1 = (sy0 + 1).min(sh - 1);
            let wy = sv - sy0 as f32;
            let inv_wy = 1.0 - wy;
            let py = y as f32 + 0.5;
            let corner_cy = if r_clamped > 0.5 {
                if py < r_clamped {
                    Some(r_clamped)
                } else if round_bottom && py > dh_f - r_clamped {
                    Some(dh_f - r_clamped)
                } else {
                    None
                }
            } else {
                None
            };

            for x in 0..dw {
                // Fast analytic corner alpha (skipped completely on interior rows)
                let mut cov = 1.0f32;
                if let Some(cy) = corner_cy {
                    let px = x as f32 + 0.5;
                    let cx = if px < r_clamped {
                        Some(r_clamped)
                    } else if px > dw_f - r_clamped {
                        Some(dw_f - r_clamped)
                    } else {
                        None
                    };
                    if let Some(cx) = cx {
                        let ddx = px - cx;
                        let ddy = py - cy;
                        let dist = (ddx * ddx + ddy * ddy).sqrt();
                        if dist >= r_clamped + 0.5 {
                            continue;
                        } else if dist > r_clamped - 0.5 {
                            cov = (r_clamped + 0.5 - dist).clamp(0.0, 1.0);
                        }
                    }
                }

                let fx = x as f32 * inv_dw;
                let su = (u0 + (u1 - u0) * fx).clamp(0.0, 1.0) * sw_max_f;
                let sx0 = (su.floor() as usize).min(sw - 1);
                let sx1 = (sx0 + 1).min(sw - 1);
                let wx = su - sx0 as f32;
                let inv_wx = 1.0 - wx;

                let o00 = (sy0 * sw + sx0) * 4;
                let o10 = (sy0 * sw + sx1) * 4;
                let o01 = (sy1 * sw + sx0) * 4;
                let o11 = (sy1 * sw + sx1) * 4;

                let w00 = inv_wx * inv_wy;
                let w10 = wx * inv_wy;
                let w01 = inv_wx * wy;
                let w11 = wx * wy;

                let br = src[o00] as f32 * w00
                    + src[o10] as f32 * w10
                    + src[o01] as f32 * w01
                    + src[o11] as f32 * w11;
                let bg = src[o00 + 1] as f32 * w00
                    + src[o10 + 1] as f32 * w10
                    + src[o01 + 1] as f32 * w01
                    + src[o11 + 1] as f32 * w11;
                let bb = src[o00 + 2] as f32 * w00
                    + src[o10 + 2] as f32 * w10
                    + src[o01 + 2] as f32 * w01
                    + src[o11 + 2] as f32 * w11;

                let fr = (tr + br * inv_ta).clamp(0.0, 255.0);
                let fg = (tg + bg * inv_ta).clamp(0.0, 255.0);
                let fb = (tb + bb * inv_ta).clamp(0.0, 255.0);

                let doff = (y * dw + x) * 4;
                dst[doff] = (fr * cov).round() as u8;
                dst[doff + 1] = (fg * cov).round() as u8;
                dst[doff + 2] = (fb * cov).round() as u8;
                dst[doff + 3] = (255.0 * cov).round() as u8;
            }
        }
    }

    /// Copies all pixels from `src` into `self` via a single `memcpy` when dimensions match.
    pub fn copy_from(&mut self, src: &Canvas) {
        if self.width() == src.width() && self.height() == src.height() {
            self.pixmap.data_mut().copy_from_slice(src.pixmap.data());
        }
    }

    /// Copies a clipped sub-rectangle `(x, y, w, h)` from `src` into `self` using row `memcpy`.
    pub fn copy_rect_from(&mut self, src: &Canvas, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 || self.width() != src.width() || self.height() != src.height() {
            return;
        }
        let cw = self.width() as i32;
        let ch = self.height() as i32;
        let x0 = x.clamp(0, cw);
        let y0 = y.clamp(0, ch);
        let x1 = (x + w).clamp(0, cw);
        let y1 = (y + h).clamp(0, ch);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = cw as usize * 4;
        let row_bytes = (x1 - x0) as usize * 4;
        let src_data = src.pixmap.data();
        let dst_data = self.pixmap.data_mut();
        for row in y0..y1 {
            let off = row as usize * stride + x0 as usize * 4;
            dst_data[off..off + row_bytes].copy_from_slice(&src_data[off..off + row_bytes]);
        }
    }

    /// Swizzle premultiplied RGBA -> premultiplied BGRA for Wayland `wl_shm::Format::Argb8888`.
    pub fn write_wl_shm_argb8888(&self, dst: &mut [u8]) {
        let src = self.pixmap.data();
        let len = src.len().min(dst.len()) & !3;
        let src = &src[..len];
        let dst = &mut dst[..len];
        for (s, d) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            let px = u32::from_ne_bytes(*s);
            let bgra = (px & 0xFF00_FF00) | ((px & 0x00FF_0000) >> 16) | ((px & 0x0000_00FF) << 16);
            *d = bgra.to_ne_bytes();
        }
    }

    /// Swizzle only a clipped sub-rectangle `(x, y, w, h)` into a full-frame BGRA buffer.
    pub fn write_wl_shm_argb8888_rect(&self, dst: &mut [u8], x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let cw = self.width() as i32;
        let ch = self.height() as i32;
        let x0 = x.clamp(0, cw);
        let y0 = y.clamp(0, ch);
        let x1 = (x + w).clamp(0, cw);
        let y1 = (y + h).clamp(0, ch);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = cw as usize * 4;
        let row_bytes = (x1 - x0) as usize * 4;
        let src_data = self.pixmap.data();
        if dst.len() < src_data.len() {
            return;
        }
        for row in y0..y1 {
            let off = row as usize * stride + x0 as usize * 4;
            let s_row = &src_data[off..off + row_bytes];
            let d_row = &mut dst[off..off + row_bytes];
            for (s, d) in s_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(d_row.as_chunks_mut::<4>().0.iter_mut())
            {
                let px = u32::from_ne_bytes(*s);
                let bgra =
                    (px & 0xFF00_FF00) | ((px & 0x00FF_0000) >> 16) | ((px & 0x0000_00FF) << 16);
                *d = bgra.to_ne_bytes();
            }
        }
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    rounded_rect_corners_path(x, y, w, h, r, r, r, r)
}

#[allow(clippy::too_many_arguments)]
fn rounded_rect_corners_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r_tl: f32,
    r_tr: f32,
    r_br: f32,
    r_bl: f32,
) -> Option<Path> {
    let mut tl = r_tl.max(0.0);
    let mut tr = r_tr.max(0.0);
    let mut br = r_br.max(0.0);
    let mut bl = r_bl.max(0.0);

    let mut scale = 1.0f32;
    if tl + tr > w && tl + tr > 0.0 {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w && bl + br > 0.0 {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h && tl + bl > 0.0 {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h && tr + br > 0.0 {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;

    const KAPPA: f32 = 0.552_284_8;
    let x1 = x + w;
    let y1 = y + h;

    let mut pb = PathBuilder::new();
    pb.move_to(x + tl, y);
    pb.line_to(x1 - tr, y);
    if tr > 0.0 {
        let k = KAPPA * tr;
        pb.cubic_to(x1 - tr + k, y, x1, y + tr - k, x1, y + tr);
    }
    pb.line_to(x1, y1 - br);
    if br > 0.0 {
        let k = KAPPA * br;
        pb.cubic_to(x1, y1 - br + k, x1 - br + k, y1, x1 - br, y1);
    }
    pb.line_to(x + bl, y1);
    if bl > 0.0 {
        let k = KAPPA * bl;
        pb.cubic_to(x + bl - k, y1, x, y1 - bl + k, x, y1 - bl);
    }
    pb.line_to(x, y + tl);
    if tl > 0.0 {
        let k = KAPPA * tl;
        pb.cubic_to(x, y + tl - k, x + tl - k, y, x + tl, y);
    }
    pb.close();
    pb.finish()
}

fn annular_sector_path(
    cx: f32,
    cy: f32,
    inner_r: f32,
    outer_r: f32,
    start_angle: f32,
    sweep_angle: f32,
) -> Option<Path> {
    let sweep = sweep_angle.clamp(-std::f32::consts::TAU, std::f32::consts::TAU);
    let steps = ((sweep.abs() * outer_r * 0.35).ceil() as usize).clamp(8, 128);
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start_angle + sweep * t;
        let px = cx + outer_r * a.cos();
        let py = cy + outer_r * a.sin();
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    if inner_r > 0.5 {
        for i in (0..=steps).rev() {
            let t = i as f32 / steps as f32;
            let a = start_angle + sweep * t;
            pb.line_to(cx + inner_r * a.cos(), cy + inner_r * a.sin());
        }
    } else {
        pb.line_to(cx, cy);
    }
    pb.close();
    pb.finish()
}

/// The source pixels one target pixel covers along one axis when an image is shrunk.
struct SourceSpan {
    first: usize,
    /// One past the last one; at least `first + 1`.
    end: usize,
    /// How much of the first and the last one is covered; those in between count whole.
    first_weight: f32,
    last_weight: f32,
    /// 1 / sum of all weights.
    norm: f32,
}

impl SourceSpan {
    /// For the target pixel at `pos` of an image starting at `origin`, `step` (> 1) source
    /// pixels per target pixel and `len` source pixels in all.
    fn new(pos: i32, origin: f64, step: f64, len: u32) -> Self {
        let max = len as f64;
        let from = ((pos as f64 - origin) * step).clamp(0.0, max - 1.0);
        let to = ((pos as f64 + 1.0 - origin) * step).clamp(from + 1e-3, max);
        let first = from as usize;
        let end = (to.ceil() as usize).clamp(first + 1, len as usize);
        let (first_weight, last_weight) = if end == first + 1 {
            (1.0, 1.0)
        } else {
            (
                (first as f64 + 1.0 - from) as f32,
                (to - (end as f64 - 1.0)) as f32,
            )
        };
        let sum = if end == first + 1 {
            1.0
        } else {
            first_weight + last_weight + (end - first - 2) as f32
        };
        Self {
            first,
            end,
            first_weight,
            last_weight,
            norm: 1.0 / sum,
        }
    }

    fn weight(&self, i: usize) -> f32 {
        if i == self.first {
            self.first_weight
        } else if i + 1 == self.end {
            self.last_weight
        } else {
            1.0
        }
    }
}

/// Averages the source pixels of `rows` x each of `cols` into `sums`: colours multiplied by
/// alpha (0..=255) and alpha (0..=1).
fn average_source_rows(
    src: &[u8],
    src_w: usize,
    rows: &SourceSpan,
    cols: &[SourceSpan],
    sums: &mut [[f32; 4]],
) {
    #[inline(always)]
    fn add(sum: &mut [f32; 4], p: &[u8; 4], w: f32) {
        let a = p[3] as f32 * w;
        sum[0] += p[0] as f32 * a;
        sum[1] += p[1] as f32 * a;
        sum[2] += p[2] as f32 * a;
        sum[3] += a;
    }
    sums.fill([0.0; 4]);
    for y in rows.first..rows.end {
        let row = src[y * src_w * 4..(y + 1) * src_w * 4].as_chunks::<4>().0;
        let wy = rows.weight(y);
        for (col, sum) in cols.iter().zip(sums.iter_mut()) {
            let px = &row[col.first..col.end];
            let mut line = [0.0f32; 4];
            add(&mut line, &px[0], col.first_weight);
            if let [_, middle @ .., last] = px {
                for p in middle {
                    add(&mut line, p, 1.0);
                }
                add(&mut line, last, col.last_weight);
            }
            for (s, l) in sum.iter_mut().zip(line) {
                *s += l * wy;
            }
        }
    }
    for (col, sum) in cols.iter().zip(sums.iter_mut()) {
        let norm = col.norm * rows.norm / 255.0;
        for s in sum.iter_mut() {
            *s *= norm;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_rgba_scaled_smooth_downscales_and_upscales_without_dark_halo() {
        // 4x4 image: left half transparent black (0,0,0,0), right half opaque white (255,255,255,255)
        let mut src = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 2..4 {
                let off = (y * 4 + x) * 4;
                src[off] = 255;
                src[off + 1] = 255;
                src[off + 2] = 255;
                src[off + 3] = 255;
            }
        }
        // Downscale 4x4 -> 2x2 onto black background: left col stays black, right col stays white
        let mut c = Canvas::new(4, 4).unwrap();
        c.clear(Color::rgba(0, 0, 0, 255));
        c.draw_rgba_scaled_smooth(&src, 4, 4, 0, 0, 2, 2);
        let bytes = c.as_rgba_bytes();
        assert_eq!(&bytes[0..4], &[0, 0, 0, 255]);
        assert_eq!(&bytes[4..8], &[255, 255, 255, 255]);

        // Downscale 4x4 -> 1x1 onto pure white background: semi-transparent white over white stays pure white (no dark fringe!)
        let mut c2 = Canvas::new(2, 2).unwrap();
        c2.clear(Color::WHITE);
        c2.draw_rgba_scaled_smooth(&src, 4, 4, 0, 0, 1, 1);
        assert_eq!(&c2.as_rgba_bytes()[0..4], &[255, 255, 255, 255]);

        // Upscale 2x2 -> 4x4 onto white background: stays pure white without dark fringe
        let src2 = [
            0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255,
        ];
        let mut c3 = Canvas::new(4, 4).unwrap();
        c3.clear(Color::WHITE);
        c3.draw_rgba_scaled_smooth(&src2, 2, 2, 0, 0, 4, 4);
        assert_eq!(&c3.as_rgba_bytes()[0..4], &[255, 255, 255, 255]);
        assert_eq!(
            &c3.as_rgba_bytes()[((4 + 2) * 4)..((4 + 2) * 4 + 4)],
            &[255, 255, 255, 255]
        );
    }

    #[test]
    fn draw_rgba_rounded_clips_corners_and_preserves_center() {
        let src = vec![255u8; 16 * 16 * 4]; // solid white 16x16
        let mut c = Canvas::new(16, 16).unwrap();
        c.clear(Color::rgba(0, 0, 0, 255));
        c.draw_rgba_rounded(&src, 16, 16, 0, 0, 16, 16, 6.0);
        let bytes = c.as_rgba_bytes();
        // Top-left corner (0,0) must stay black (clipped out by radius 6)
        assert_eq!(&bytes[0..4], &[0, 0, 0, 255]);
        // Center pixel (8,8) must be opaque white
        let center = (8 * 16 + 8) * 4;
        assert_eq!(&bytes[center..center + 4], &[255, 255, 255, 255]);
    }

    #[test]
    fn blur_downsampled_and_frosted_backdrop_smooth_gradient() {
        let mut wp = Canvas::new(64, 64).unwrap();
        wp.clear(Color::rgba(20, 40, 80, 255));
        wp.fill_rect_fast(32, 0, 32, 64, Color::rgba(220, 120, 40, 255));
        let blurred = wp.blur_downsampled(16).expect("blur_downsampled");
        assert_eq!(blurred.width(), 16);
        assert_eq!(blurred.height(), 16);
        // Center seam should be smoothly blended between left & right colors
        let mid = (8 * 16 + 8) * 4;
        let b = blurred.as_rgba_bytes();
        assert!(
            b[mid] > 40 && b[mid] < 200,
            "expected blurred red channel, got {}",
            b[mid]
        );

        let mut bar = Canvas::new(32, 16).unwrap();
        bar.clear(Color::TRANSPARENT);
        bar.fill_frosted_backdrop(
            &blurred,
            0.0,
            0.0,
            1.0,
            1.0,
            Color::rgba(20, 24, 34, 180),
            4.0,
            false,
        );
        assert_eq!(bar.as_rgba_bytes()[3], 0); // top-left corner clipped
        let mid_bar = (8 * 32 + 16) * 4;
        assert_eq!(bar.as_rgba_bytes()[mid_bar + 3], 255); // interior opaque frosted glass
    }

    #[test]
    fn fill_rounded_rect_corners_clips_only_requested_corners() {
        let mut top = Canvas::new(24, 16).unwrap();
        top.clear(Color::TRANSPARENT);
        top.fill_rounded_rect_corners(0.0, 0.0, 24.0, 16.0, 6.0, 6.0, 0.0, 0.0, Color::WHITE);
        let b = top.as_rgba_bytes();
        // Top corners clipped (transparent)
        assert_eq!(b[3], 0);
        assert_eq!(b[23 * 4 + 3], 0);
        // Bottom corners sharp (opaque)
        assert_eq!(b[(15 * 24) * 4 + 3], 255);
        assert_eq!(b[(15 * 24 + 23) * 4 + 3], 255);

        let mut bot = Canvas::new(24, 16).unwrap();
        bot.clear(Color::TRANSPARENT);
        bot.fill_rounded_rect_corners(0.0, 0.0, 24.0, 16.0, 0.0, 0.0, 6.0, 6.0, Color::WHITE);
        let b2 = bot.as_rgba_bytes();
        // Top corners sharp (opaque)
        assert_eq!(b2[3], 255);
        assert_eq!(b2[23 * 4 + 3], 255);
        // Bottom corners clipped (transparent)
        assert_eq!(b2[(15 * 24) * 4 + 3], 0);
        assert_eq!(b2[(15 * 24 + 23) * 4 + 3], 0);
    }

    fn shrink(rgba: &[u8], w: u32, h: u32, zoom: f64, dst: u32) -> Vec<[u8; 4]> {
        let mut c = Canvas::new(dst, dst).unwrap();
        c.clear(Color::rgba(1, 2, 3, 255));
        c.blit_rgba_viewport(
            rgba,
            w,
            h,
            0,
            0,
            dst as i32,
            dst as i32,
            0.0,
            0.0,
            zoom,
            Color::rgba(200, 200, 200, 255),
            Color::rgba(200, 200, 200, 255),
        );
        c.as_rgba_bytes().as_chunks::<4>().0.to_vec()
    }

    #[test]
    fn shrunk_images_average_every_source_pixel() {
        // Hairlines (one black column in 8, one in 5) on white, as in a scanned page.
        for (every, zoom) in [(8u32, 0.125f64), (8, 0.25), (5, 0.3), (5, 0.07)] {
            let (w, h) = (400u32, 400u32);
            let rgba: Vec<u8> = (0..w * h)
                .flat_map(|i| {
                    let v = if (i % w) % every == every / 2 { 0 } else { 255 };
                    [v, v, v, 255]
                })
                .collect();
            let dst = (w as f64 * zoom) as u32;
            let out = shrink(&rgba, w, h, zoom, dst);
            // No line gets lost: the picture is as bright as the original.
            let mean = out.iter().map(|p| p[0] as f64).sum::<f64>() / out.len() as f64;
            let want = 255.0 * (1.0 - 1.0 / every as f64);
            assert!(
                (mean - want).abs() < 3.0,
                "{every} {zoom}: {mean} vs {want}"
            );
            // One pixel per line spacing or more: an even grey instead of single lines.
            if zoom * every as f64 <= 1.0 {
                let (lo, hi) = out.iter().fold((255, 0), |(lo, hi), p| {
                    (std::cmp::min(lo, p[0]), std::cmp::max(hi, p[0]))
                });
                assert!(hi - lo < 100, "{every} {zoom}: {lo}..{hi}");
            }
            assert!(out.iter().all(|p| p[3] == 255));
        }
        // Transparent pixels show the checkerboard and do not bleed their colour.
        let rgba: Vec<u8> = (0..64)
            .flat_map(|i| {
                if i % 2 == 0 {
                    [100, 0, 0, 255]
                } else {
                    [0, 255, 0, 0]
                }
            })
            .collect();
        let out = shrink(&rgba, 8, 8, 0.25, 2);
        assert!(out.iter().all(|p| *p == [150, 100, 100, 255]), "{out:?}");
    }

    #[test]
    fn shrinking_large_images_in_bands_leaves_no_seams() {
        // Large enough for several threads; panned so that it is cut off on all sides.
        let (w, h) = (2400u32, 2000u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                [(x / 10) as u8, (y / 8) as u8, 77, 255]
            })
            .collect();
        let mut c = Canvas::new(700, 500).unwrap();
        c.clear(Color::rgba(1, 2, 3, 255));
        let (ox, oy, zoom) = (-33.3, -21.7, 0.31);
        let chk = Color::rgba(0, 0, 0, 255);
        c.blit_rgba_viewport(&rgba, w, h, 5, 7, 650, 450, ox, oy, zoom, chk, chk);
        let out = c.as_rgba_bytes().as_chunks::<4>().0;
        for py in 0..500i32 {
            for px in 0..700i32 {
                let p = out[(py * 700 + px) as usize];
                if !(5..655).contains(&px) || !(7..457).contains(&py) {
                    assert_eq!(p, [1, 2, 3, 255], "outside {px},{py}");
                    continue;
                }
                let sx = (px as f64 + 0.5 - ox) / zoom;
                let sy = (py as f64 + 0.5 - oy) / zoom;
                assert!((p[0] as f64 - sx / 10.0).abs() <= 1.6, "{px},{py}: {p:?}");
                assert!((p[1] as f64 - sy / 8.0).abs() <= 1.6, "{px},{py}: {p:?}");
                assert_eq!(p[2], 77);
            }
        }
    }
}
