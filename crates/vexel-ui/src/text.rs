use std::collections::HashMap;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style as FontStyle, SwashCache, Weight, Wrap};

use crate::canvas::Canvas;
use crate::color::Color;

const MAX_LABEL_CACHE_ENTRIES: usize = 1536;
const MAX_CACHED_TEXT_BYTES: usize = 180;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TextCacheKey {
    text: String,
    family: String,
    monospace: bool,
    size_tenths: u32,
    bold: bool,
}

#[derive(Debug, Clone)]
struct CachedLabel {
    text_w: f32,
    line_h: f32,
    offset_x: i32,
    offset_y: i32,
    width: u32,
    height: u32,
    mask: Vec<u8>,
}

/// Pre-rasterized single-cell alpha mask for ultra-fast monospace terminal grid rendering.
#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub mask: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy)]
pub struct TextStyle<'a> {
    pub font_family: Option<&'a str>,
    pub monospace: bool,
    pub size: f32,
    pub bold: bool,
    pub color: Color,
    pub align: TextAlign,
}

impl<'a> Default for TextStyle<'a> {
    fn default() -> Self {
        Self {
            font_family: None,
            monospace: false,
            size: 13.0,
            bold: false,
            color: Color::WHITE,
            align: TextAlign::Left,
        }
    }
}

pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    label_cache: HashMap<TextCacheKey, CachedLabel>,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
            label_cache: HashMap::with_capacity(256),
        }
    }

    fn cache_key(text: &str, style: &TextStyle<'_>) -> TextCacheKey {
        TextCacheKey {
            text: text.to_string(),
            family: style.font_family.unwrap_or("").to_string(),
            monospace: style.monospace,
            size_tenths: (style.size.max(8.0) * 10.0).round() as u32,
            bold: style.bold,
        }
    }

    fn rasterize_label(&mut self, text: &str, style: &TextStyle<'_>) -> CachedLabel {
        let size = style.size.max(8.0);
        let line_h = (size * 1.32).ceil();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(4096.0), Some(line_h * 2.0));
        buffer.set_text(
            &mut self.font_system,
            text,
            Self::build_attrs(style),
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let text_w = buffer
            .layout_runs()
            .next()
            .map(|r| r.line_w)
            .unwrap_or(0.0);

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut samples: Vec<(i32, i32, u8)> = Vec::new();

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            Color::WHITE.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                for dy in 0..h as i32 {
                    let py = gy + dy;
                    for dx in 0..w as i32 {
                        let px = gx + dx;
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                        samples.push((px, py, a));
                    }
                }
            },
        );

        if samples.is_empty() {
            return CachedLabel {
                text_w,
                line_h,
                offset_x: 0,
                offset_y: 0,
                width: 0,
                height: 0,
                mask: Vec::new(),
            };
        }

        let width = (max_x - min_x + 1) as u32;
        let height = (max_y - min_y + 1) as u32;
        let mut mask = vec![0u8; (width * height) as usize];
        for (px, py, a) in samples {
            let idx = ((py - min_y) as u32 * width + (px - min_x) as u32) as usize;
            if a > mask[idx] {
                mask[idx] = a;
            }
        }

        CachedLabel {
            text_w,
            line_h,
            offset_x: min_x,
            offset_y: min_y,
            width,
            height,
            mask,
        }
    }

    fn build_attrs<'a>(style: &TextStyle<'a>) -> Attrs<'a> {
        let family = match style.font_family {
            Some(name) if !name.is_empty() => Family::Name(name),
            _ if style.monospace => Family::Monospace,
            _ => Family::SansSerif,
        };
        let weight = if style.bold {
            Weight::SEMIBOLD
        } else {
            Weight::NORMAL
        };
        Attrs::new().family(family).weight(weight)
    }

    pub fn measure_width(&mut self, text: &str, style: TextStyle<'_>) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        if text.len() <= MAX_CACHED_TEXT_BYTES {
            let key = Self::cache_key(text, &style);
            if let Some(cached) = self.label_cache.get(&key) {
                return cached.text_w;
            }
            if self.label_cache.len() >= MAX_LABEL_CACHE_ENTRIES {
                self.label_cache.clear();
            }
            let cached = self.rasterize_label(text, &style);
            let w = cached.text_w;
            self.label_cache.insert(key, cached);
            return w;
        }
        let size = style.size.max(8.0);
        let line_h = (size * 1.35).ceil();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(4096.0), Some(line_h * 2.0));
        buffer.set_text(
            &mut self.font_system,
            text,
            Self::build_attrs(&style),
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0_f32, f32::max)
    }

    /// Draws single-line text vertically centered inside `(x, y, max_w, max_h)`, clipped cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: i32,
        y: i32,
        max_w: i32,
        max_h: i32,
        style: TextStyle<'_>,
    ) {
        if text.is_empty() || max_w <= 2 || max_h <= 2 || style.color.a == 0 {
            return;
        }

        if text.len() <= MAX_CACHED_TEXT_BYTES {
            let key = Self::cache_key(text, &style);
            if !self.label_cache.contains_key(&key) {
                if self.label_cache.len() >= MAX_LABEL_CACHE_ENTRIES {
                    self.label_cache.clear();
                }
                let cached = self.rasterize_label(text, &style);
                self.label_cache.insert(key.clone(), cached);
            }
            if let Some(cached) = self.label_cache.get(&key) {
                let offset_x = match style.align {
                    TextAlign::Left => x,
                    TextAlign::Center => x + ((max_w as f32 - cached.text_w) * 0.5).round() as i32,
                    TextAlign::Right => x + (max_w as f32 - cached.text_w).round() as i32,
                };
                let offset_y = y + ((max_h as f32 - cached.line_h) * 0.5).round() as i32;
                canvas.blit_alpha_mask_clipped(
                    &cached.mask,
                    cached.width,
                    cached.height,
                    offset_x + cached.offset_x,
                    offset_y + cached.offset_y,
                    x,
                    y,
                    x + max_w,
                    y + max_h,
                    style.color,
                );
                return;
            }
        }

        let size = style.size.max(8.0);
        let line_h = (size * 1.32).ceil();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(max_w as f32 + 64.0), Some(line_h * 2.0));
        buffer.set_text(
            &mut self.font_system,
            text,
            Self::build_attrs(&style),
            Shaping::Advanced,
        );
        buffer.shape_until_scroll(&mut self.font_system, false);

        let text_w = buffer
            .layout_runs()
            .next()
            .map(|r| r.line_w)
            .unwrap_or(0.0);

        let offset_x = match style.align {
            TextAlign::Left => x,
            TextAlign::Center => x + ((max_w as f32 - text_w) * 0.5).round() as i32,
            TextAlign::Right => x + (max_w as f32 - text_w).round() as i32,
        };
        let offset_y = y + ((max_h as f32 - line_h) * 0.5).round() as i32;

        let clip_x0 = x;
        let clip_y0 = y;
        let clip_x1 = x + max_w;
        let clip_y1 = y + max_h;

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            style.color.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                let px_color = Color::rgba(color.r(), color.g(), color.b(), a);
                for dy in 0..h as i32 {
                    let py = offset_y + gy + dy;
                    if py < clip_y0 || py >= clip_y1 {
                        continue;
                    }
                    for dx in 0..w as i32 {
                        let px = offset_x + gx + dx;
                        if px < clip_x0 || px >= clip_x1 {
                            continue;
                        }
                        canvas.blend_pixel(px, py, px_color);
                    }
                }
            },
        );
    }

    /// Computes exact integer cell `(width, height)` for a monospace font at `size_px`.
    pub fn measure_mono_cell(&mut self, font_family: Option<&str>, size_px: f32) -> (i32, i32) {
        let size = size_px.max(8.0);
        let line_h = (size * 1.28).ceil();
        let w = self.measure_width(
            "M",
            TextStyle {
                font_family,
                monospace: true,
                size,
                bold: false,
                color: Color::WHITE,
                align: TextAlign::Left,
            },
        );
        ((w.ceil() as i32).max(6), (line_h as i32).max(10))
    }

    /// Rasterizes a single monospace glyph into a tight alpha mask for caching in `vexel-term`.
    pub fn rasterize_mono_glyph(
        &mut self,
        ch: char,
        font_family: Option<&str>,
        size_px: f32,
        bold: bool,
        italic: bool,
    ) -> RasterizedGlyph {
        let size = size_px.max(8.0);
        let line_h = (size * 1.28).ceil();
        let mut s = [0u8; 4];
        let text = ch.encode_utf8(&mut s);

        let family = match font_family {
            Some(name) if !name.is_empty() => Family::Name(name),
            _ => Family::Monospace,
        };
        let attrs = Attrs::new()
            .family(family)
            .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
            .style(if italic { FontStyle::Italic } else { FontStyle::Normal });

        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(size, line_h));
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        buffer.set_size(&mut self.font_system, Some(size * 3.0), Some(line_h * 2.0));
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut samples: Vec<(i32, i32, u8)> = Vec::new();

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            Color::WHITE.to_cosmic(),
            |gx, gy, w, h, color| {
                let a = color.a();
                if a == 0 {
                    return;
                }
                for dy in 0..h as i32 {
                    for dx in 0..w as i32 {
                        let px = gx + dx;
                        let py = gy + dy;
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                        samples.push((px, py, a));
                    }
                }
            },
        );

        if samples.is_empty() {
            return RasterizedGlyph {
                width: 0,
                height: 0,
                offset_x: 0,
                offset_y: 0,
                mask: Vec::new(),
            };
        }

        let width = (max_x - min_x + 1) as u32;
        let height = (max_y - min_y + 1) as u32;
        let mut mask = vec![0u8; (width * height) as usize];
        for (px, py, a) in samples {
            let idx = ((py - min_y) as u32 * width + (px - min_x) as u32) as usize;
            if a > mask[idx] {
                mask[idx] = a;
            }
        }

        RasterizedGlyph {
            width,
            height,
            offset_x: min_x,
            offset_y: min_y,
            mask,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_rounded_rect_and_text() {
        let mut canvas = Canvas::new(240, 36).unwrap();
        canvas.clear(Color::from_hex("#181b24").unwrap());
        canvas.fill_rounded_rect(4.0, 4.0, 232.0, 28.0, 5.0, Color::from_hex("#1a1e28").unwrap());

        let mut text = TextEngine::new();
        let w = text.measure_width("VEXEL DE — Terminal", TextStyle::default());
        assert!(w > 20.0);
        text.draw_text(&mut canvas, "VEXEL DE — Terminal", 10, 0, 220, 36, TextStyle::default());

        let mut shm = vec![0u8; canvas.as_rgba_bytes().len()];
        canvas.write_wl_shm_argb8888(&mut shm);
        assert!(shm.iter().any(|&b| b != 0));
    }
}
