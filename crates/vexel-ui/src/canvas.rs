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
