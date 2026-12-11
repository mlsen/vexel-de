use crate::canvas::Canvas;
use crate::color::Color;

/// Preset wallpaper recipe matching the 3 VEXEL DE Mockup themes (`mockups/styles.css`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperPreset {
    SlateCarbon,
    FrostedFluent,
    CrispDaylight,
    Custom,
}

impl WallpaperPreset {
    pub fn from_theme_id(id: &str) -> Self {
        match id {
            "slate-carbon" => Self::SlateCarbon,
            "frosted-fluent" => Self::FrostedFluent,
            "crisp-daylight" => Self::CrispDaylight,
            _ => Self::Custom,
        }
    }
}

struct RadialGlow {
    cx: f32, // normalized 0..1
    cy: f32, // normalized 0..1
    rx: f32, // normalized ellipse radius X
    ry: f32, // normalized ellipse radius Y
    r: f32,
    g: f32,
    b: f32,
    alpha: f32,
}

/// Procedurally renders the exact VEXEL Mockup desktop wallpaper (multi-stop gradient,
/// soft radial aurora glows, and subtle precision dot-grid) directly into a `Canvas`.
/// Runs once per theme/resolution change and is cached as a GPU texture in `vexel-wm`.
pub fn render_theme_wallpaper(
    width: u32,
    height: u32,
    theme_id: &str,
    fallback_bg: Color,
    fallback_accent: Color,
    dot_scale: f32,
) -> Option<Canvas> {
    let w = width.max(1);
    let h = height.max(1);
    let mut canvas = Canvas::new(w, h)?;

    let preset = WallpaperPreset::from_theme_id(theme_id);
    let (c0, c1, c2, angle_deg, glows, dot_step, dot_rgba): (
        [f32; 3],
        [f32; 3],
        [f32; 3],
        f32,
        Vec<RadialGlow>,
        Option<i32>,
        [f32; 4],
    ) = match preset {
        WallpaperPreset::SlateCarbon => (
            [13.0, 16.0, 22.0], // #0d1016
            [18.0, 23.0, 34.0], // #121722
            [10.0, 12.0, 17.0], // #0a0c11
            160.0,
            vec![
                RadialGlow {
                    cx: 0.25,
                    cy: 0.20,
                    rx: 0.52,
                    ry: 0.52,
                    r: 56.0,
                    g: 130.0,
                    b: 246.0,
                    alpha: 0.16,
                },
                RadialGlow {
                    cx: 0.80,
                    cy: 0.75,
                    rx: 0.56,
                    ry: 0.56,
                    r: 30.0,
                    g: 41.0,
                    b: 59.0,
                    alpha: 0.38,
                },
            ],
            Some((22.0 * dot_scale.max(1.0)).round() as i32),
            [255.0, 255.0, 255.0, 0.042],
        ),
        WallpaperPreset::FrostedFluent => (
            [11.0, 17.0, 30.0], // #0b111e
            [17.0, 28.0, 50.0], // #111c32
            [10.0, 16.0, 27.0], // #0a101b
            145.0,
            vec![
                RadialGlow {
                    cx: 0.18,
                    cy: 0.82,
                    rx: 0.54,
                    ry: 0.54,
                    r: 96.0,
                    g: 139.0,
                    b: 255.0,
                    alpha: 0.38,
                },
                RadialGlow {
                    cx: 0.82,
                    cy: 0.22,
                    rx: 0.50,
                    ry: 0.50,
                    r: 124.0,
                    g: 92.0,
                    b: 230.0,
                    alpha: 0.32,
                },
                RadialGlow {
                    cx: 0.52,
                    cy: 0.48,
                    rx: 0.65,
                    ry: 0.65,
                    r: 28.0,
                    g: 72.0,
                    b: 118.0,
                    alpha: 0.36,
                },
            ],
            None,
            [0.0, 0.0, 0.0, 0.0],
        ),
        WallpaperPreset::CrispDaylight => (
            [215.0, 221.0, 230.0], // #d7dde6
            [207.0, 215.0, 226.0], // #cfd7e2
            [197.0, 206.0, 219.0], // #c5cedb
            155.0,
            vec![RadialGlow {
                cx: 0.20,
                cy: 0.25,
                rx: 0.52,
                ry: 0.52,
                r: 37.0,
                g: 99.0,
                b: 235.0,
                alpha: 0.09,
            }],
            Some((18.0 * dot_scale.max(1.0)).round() as i32),
            [15.0, 23.0, 42.0, 0.062],
        ),
        WallpaperPreset::Custom => (
            [
                fallback_bg.r as f32 * 0.92,
                fallback_bg.g as f32 * 0.92,
                fallback_bg.b as f32 * 0.92,
            ],
            [fallback_bg.r as f32, fallback_bg.g as f32, fallback_bg.b as f32],
            [
                fallback_bg.r as f32 * 0.84,
                fallback_bg.g as f32 * 0.84,
                fallback_bg.b as f32 * 0.84,
            ],
            155.0,
            vec![RadialGlow {
                cx: 0.24,
                cy: 0.22,
                rx: 0.52,
                ry: 0.52,
                r: fallback_accent.r as f32,
                g: fallback_accent.g as f32,
                b: fallback_accent.b as f32,
                alpha: 0.14,
            }],
            None,
            [0.0, 0.0, 0.0, 0.0],
        ),
    };

    // Direction vector for CSS linear-gradient angle (0deg = bottom-to-top, 180deg = top-to-bottom)
    let rad = angle_deg.to_radians();
    let dx = rad.sin();
    let dy = -rad.cos();
    // Project corners to normalize t in [0, 1]
    let min_p = 0.0_f32.min(dx).min(dy).min(dx + dy);
    let max_p = 0.0_f32.max(dx).max(dy).max(dx + dy);
    let inv_span = 1.0 / (max_p - min_p).max(1e-4);

    let inv_w = 1.0 / (w.saturating_sub(1).max(1)) as f32;
    let inv_h = 1.0 / (h.saturating_sub(1).max(1)) as f32;

    let step = dot_step.unwrap_or(0).max(0);
    let dot_r = (dot_scale.max(1.0) * 0.85).round().max(1.0) as i32;

    let data = canvas.as_rgba_bytes_mut();
    for y in 0..h {
        let ny = y as f32 * inv_h;
        let row_off = (y * w * 4) as usize;
        let dot_y = step > 0 && ((y as i32) % step) < dot_r;

        for x in 0..w {
            let nx = x as f32 * inv_w;
            let t = ((nx * dx + ny * dy - min_p) * inv_span).clamp(0.0, 1.0);

            let (mut r, mut g, mut b) = if t < 0.5 {
                let k = t * 2.0;
                (
                    c0[0] + (c1[0] - c0[0]) * k,
                    c0[1] + (c1[1] - c0[1]) * k,
                    c0[2] + (c1[2] - c0[2]) * k,
                )
            } else {
                let k = (t - 0.5) * 2.0;
                (
                    c1[0] + (c2[0] - c1[0]) * k,
                    c1[1] + (c2[1] - c1[1]) * k,
                    c1[2] + (c2[2] - c1[2]) * k,
                )
            };

            // Layer soft radial glows (smoothstep falloff matches CSS radial-gradient)
            for gl in &glows {
                let gx = (nx - gl.cx) / gl.rx;
                let gy = (ny - gl.cy) / gl.ry;
                let d2 = gx * gx + gy * gy;
                if d2 < 1.0 {
                    let dist = d2.sqrt();
                    let falloff = (1.0 - dist) * (1.0 - dist);
                    let a = gl.alpha * falloff;
                    r += (gl.r - r) * a;
                    g += (gl.g - g) * a;
                    b += (gl.b - b) * a;
                }
            }

            // Precision dot-grid pattern (Slate Carbon & Crisp Daylight)
            if dot_y && ((x as i32) % step) < dot_r {
                let a = dot_rgba[3];
                r += (dot_rgba[0] - r) * a;
                g += (dot_rgba[1] - g) * a;
                b += (dot_rgba[2] - b) * a;
            }

            // Tiny ordered dither to completely eliminate 8-bit gradient banding
            let dither = (((x ^ y) & 1) as f32 - 0.5) * 0.5;
            let off = row_off + (x as usize) * 4;
            data[off] = (r + dither).clamp(0.0, 255.0) as u8;
            data[off + 1] = (g + dither).clamp(0.0, 255.0) as u8;
            data[off + 2] = (b + dither).clamp(0.0, 255.0) as u8;
            data[off + 3] = 255;
        }
    }

    Some(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_all_three_mockup_wallpapers() {
        for id in ["slate-carbon", "frosted-fluent", "crisp-daylight"] {
            let c = render_theme_wallpaper(128, 72, id, Color::BLACK, Color::WHITE, 1.0)
                .expect("wallpaper canvas");
            assert_eq!(c.width(), 128);
            assert_eq!(c.height(), 72);
            // Must be fully opaque
            assert_eq!(c.as_rgba_bytes()[3], 255);
        }
    }
}
