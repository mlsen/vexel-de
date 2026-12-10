use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};

use crate::canvas::Canvas;
use crate::color::Color;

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
