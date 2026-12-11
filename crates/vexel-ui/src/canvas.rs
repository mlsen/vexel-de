use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::color::Color;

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
                    data[off + 1] = (sg + (data[off + 1] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 2] = (sb + (data[off + 2] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 3] = (sa + (data[off + 3] as u32 * inv_sa + 127) / 255).min(255) as u8;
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
                    (cov * base_a + 127) / 255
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
                    let sr = (cr * sa + 127) / 255;
                    let sg = (cg * sa + 127) / 255;
                    let sb = (cb * sa + 127) / 255;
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
        if mw == 0 || mh == 0 || color.a == 0 {
            return;
        }
        let cw = self.pixmap.width() as i32;
        let ch = self.pixmap.height() as i32;
        let data = self.pixmap.data_mut();
        let base_a = color.a as u32;

        for gy in 0..mh as i32 {
            let py = dst_y + gy;
            if py < 0 || py >= ch {
                continue;
            }
            let row_dst = (py * cw) as usize;
            let row_src = (gy as usize) * (mw as usize);
            for gx in 0..mw as i32 {
                let px = dst_x + gx;
                if px < 0 || px >= cw {
                    continue;
                }
                let cov = mask[row_src + gx as usize] as u32;
                if cov == 0 {
                    continue;
                }
                let sa = (cov * base_a + 127) / 255;
                if sa == 0 {
                    continue;
                }
                let off = (row_dst + px as usize) * 4;
                if sa == 255 {
                    data[off] = color.r;
                    data[off + 1] = color.g;
                    data[off + 2] = color.b;
                    data[off + 3] = 255;
                } else {
                    let inv_sa = 255 - sa;
                    let sr = (color.r as u32 * sa + 127) / 255;
                    let sg = (color.g as u32 * sa + 127) / 255;
                    let sb = (color.b as u32 * sa + 127) / 255;
                    data[off] = (sr + (data[off] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 1] = (sg + (data[off + 1] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 2] = (sb + (data[off + 2] as u32 * inv_sa + 127) / 255).min(255) as u8;
                    data[off + 3] = (sa + (data[off + 3] as u32 * inv_sa + 127) / 255).min(255) as u8;
                }
            }
        }
    }

    /// Blits a straight-alpha RGBA image scaled cleanly into `(dst_x, dst_y, dst_w, dst_h)`.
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
        if src_rgba.len() < (src_w as usize * src_h as usize * 4) {
            return;
        }
        for dy in 0..dst_h {
            let sy = ((dy as u64 * src_h as u64) / dst_h as u64).min(src_h as u64 - 1) as usize;
            for dx in 0..dst_w {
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
        if src_rgba.len() < sw * sh * 4 {
            return;
        }

        let downscale = (dst_w as u32) < src_w || (dst_h as u32) < src_h;
        let sw_f = src_w as f32;
        let sh_f = src_h as f32;
        let dw_f = dst_w as f32;
        let dh_f = dst_h as f32;

        if downscale {
            for dy in 0..dst_h {
                let fy0 = (dy as f32) * sh_f / dh_f;
                let fy1 = ((dy + 1) as f32) * sh_f / dh_f;
                let y_start = (fy0.floor() as usize).min(sh - 1);
                let y_end = (fy1.ceil() as usize).clamp(y_start + 1, sh);

                for dx in 0..dst_w {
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
            for dy in 0..dst_h {
                let fy = ((dy as f32 + 0.5) * sh_f / dh_f - 0.5).clamp(0.0, (sh - 1) as f32);
                let y0 = fy.floor() as usize;
                let y1 = (y0 + 1).min(sh - 1);
                let ty = fy - y0 as f32;
                let ity = 1.0 - ty;

                for dx in 0..dst_w {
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
        if src_rgba.len() < sw * sh * 4 {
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

        let r = radius
            .clamp(0.0, (dst_w.min(dst_h) as f32) * 0.5)
            .max(0.0);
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
                        (src_rgba[o00 + 3] as u32 * w00
                            + src_rgba[o10 + 3] as u32 * w10
                            + src_rgba[o01 + 3] as u32 * w01
                            + src_rgba[o11 + 3] as u32 * w11)
                            >> 16,
                    )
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
    /// (and crisp nearest-neighbor at >= 4x zoom) + subtle checkerboard for transparency.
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
        if src_rgba.len() < (src_w as usize * src_h as usize * 4) {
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

                    let r = ((src_rgba[o00] as u32 * w00
                        + src_rgba[o10] as u32 * w10
                        + src_rgba[o01] as u32 * w01
                        + src_rgba[o11] as u32 * w11)
                        >> 16) as u8;
                    let g = ((src_rgba[o00 + 1] as u32 * w00
                        + src_rgba[o10 + 1] as u32 * w10
                        + src_rgba[o01 + 1] as u32 * w01
                        + src_rgba[o11 + 1] as u32 * w11)
                        >> 16) as u8;
                    let b = ((src_rgba[o00 + 2] as u32 * w00
                        + src_rgba[o10 + 2] as u32 * w10
                        + src_rgba[o01 + 2] as u32 * w01
                        + src_rgba[o11 + 2] as u32 * w11)
                        >> 16) as u8;
                    let a = ((src_rgba[o00 + 3] as u32 * w00
                        + src_rgba[o10 + 3] as u32 * w10
                        + src_rgba[o01 + 3] as u32 * w01
                        + src_rgba[o11 + 3] as u32 * w11)
                        >> 16) as u8;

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

    /// Swizzle premultiplied RGBA -> premultiplied BGRA for Wayland `wl_shm::Format::Argb8888`.
    pub fn write_wl_shm_argb8888(&self, dst: &mut [u8]) {
        let src = self.pixmap.data();
        let len = src.len().min(dst.len()) & !3;
        let src = &src[..len];
        let dst = &mut dst[..len];
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            let px = u32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
            let bgra = (px & 0xFF00_FF00) | ((px & 0x00FF_0000) >> 16) | ((px & 0x0000_00FF) << 16);
            d.copy_from_slice(&bgra.to_ne_bytes());
        }
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let k = 0.552_284_8 * r;
    let x1 = x + w;
    let y1 = y + h;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x1 - r, y);
    pb.cubic_to(x1 - r + k, y, x1, y + r - k, x1, y + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x + r, y1);
    pb.cubic_to(x + r - k, y1, x, y1 - r + k, x, y1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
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
            0, 0, 0, 0, 255, 255, 255, 255,
            0, 0, 0, 0, 255, 255, 255, 255,
        ];
        let mut c3 = Canvas::new(4, 4).unwrap();
        c3.clear(Color::WHITE);
        c3.draw_rgba_scaled_smooth(&src2, 2, 2, 0, 0, 4, 4);
        assert_eq!(&c3.as_rgba_bytes()[0..4], &[255, 255, 255, 255]);
        assert_eq!(&c3.as_rgba_bytes()[((4 + 2) * 4)..((4 + 2) * 4 + 4)], &[255, 255, 255, 255]);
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
}
