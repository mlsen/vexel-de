use crate::canvas::Canvas;
use crate::color::Color;

/// Preset wallpaper recipe matching bundled VEXEL DE themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperPreset {
    SlateCarbon,
    FrostedFluent,
    CrispDaylight,
    CatppuccinLatte,
    CatppuccinFrappe,
    CatppuccinMacchiato,
    CatppuccinMocha,
    Custom,
}

impl WallpaperPreset {
    pub fn from_theme_id(id: &str) -> Self {
        match id {
            "slate-carbon" => Self::SlateCarbon,
            "frosted-fluent" => Self::FrostedFluent,
            "crisp-daylight" => Self::CrispDaylight,
            "catppuccin-latte" => Self::CatppuccinLatte,
            "catppuccin-frappe" => Self::CatppuccinFrappe,
            "catppuccin-macchiato" => Self::CatppuccinMacchiato,
            "catppuccin-mocha" => Self::CatppuccinMocha,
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

type WallpaperSpec = (
    [f32; 3],
    [f32; 3],
    [f32; 3],
    f32,
    Vec<RadialGlow>,
    Option<i32>,
    [f32; 4],
);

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
    let (c0, c1, c2, angle_deg, glows, dot_step, dot_rgba): WallpaperSpec = match preset {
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
        WallpaperPreset::CatppuccinLatte => (
            [239.0, 241.0, 245.0], // Latte Base #eff1f5
            [230.0, 233.0, 239.0], // Latte Mantle #e6e9ef
            [220.0, 224.0, 232.0], // Latte Crust #dce0e8
            150.0,
            vec![
                RadialGlow {
                    cx: 0.22,
                    cy: 0.24,
                    rx: 0.54,
                    ry: 0.54,
                    r: 136.0, // Mauve #8839ef
                    g: 57.0,
                    b: 239.0,
                    alpha: 0.11,
                },
                RadialGlow {
                    cx: 0.80,
                    cy: 0.76,
                    rx: 0.52,
                    ry: 0.52,
                    r: 114.0, // Lavender #7287fd
                    g: 135.0,
                    b: 253.0,
                    alpha: 0.12,
                },
            ],
            Some((20.0 * dot_scale.max(1.0)).round() as i32),
            [76.0, 79.0, 105.0, 0.055],
        ),
        WallpaperPreset::CatppuccinFrappe => (
            [41.0, 44.0, 60.0], // Frappé Mantle #292c3c
            [48.0, 52.0, 70.0], // Frappé Base #303446
            [35.0, 38.0, 52.0], // Frappé Crust #232634
            152.0,
            vec![
                RadialGlow {
                    cx: 0.22,
                    cy: 0.22,
                    rx: 0.56,
                    ry: 0.56,
                    r: 202.0, // Mauve #ca9ee6
                    g: 158.0,
                    b: 230.0,
                    alpha: 0.17,
                },
                RadialGlow {
                    cx: 0.80,
                    cy: 0.78,
                    rx: 0.54,
                    ry: 0.54,
                    r: 133.0, // Sapphire #85c1dc
                    g: 193.0,
                    b: 220.0,
                    alpha: 0.14,
                },
            ],
            Some((22.0 * dot_scale.max(1.0)).round() as i32),
            [198.0, 208.0, 245.0, 0.04],
        ),
        WallpaperPreset::CatppuccinMacchiato => (
            [30.0, 32.0, 48.0], // Macchiato Mantle #1e2030
            [36.0, 39.0, 58.0], // Macchiato Base #24273a
            [24.0, 25.0, 38.0], // Macchiato Crust #181926
            150.0,
            vec![
                RadialGlow {
                    cx: 0.24,
                    cy: 0.20,
                    rx: 0.55,
                    ry: 0.55,
                    r: 198.0, // Mauve #c6a0f6
                    g: 160.0,
                    b: 246.0,
                    alpha: 0.19,
                },
                RadialGlow {
                    cx: 0.80,
                    cy: 0.76,
                    rx: 0.54,
                    ry: 0.54,
                    r: 125.0, // Sapphire #7dc4e4
                    g: 196.0,
                    b: 228.0,
                    alpha: 0.15,
                },
                RadialGlow {
                    cx: 0.72,
                    cy: 0.24,
                    rx: 0.42,
                    ry: 0.42,
                    r: 245.0, // Pink #f5bde6
                    g: 189.0,
                    b: 230.0,
                    alpha: 0.08,
                },
            ],
            Some((22.0 * dot_scale.max(1.0)).round() as i32),
            [202.0, 211.0, 245.0, 0.04],
        ),
        WallpaperPreset::CatppuccinMocha => (
            [24.0, 24.0, 37.0], // Mocha Mantle #181825
            [30.0, 30.0, 46.0], // Mocha Base #1e1e2e
            [17.0, 17.0, 27.0], // Mocha Crust #11111b
            150.0,
            vec![
                RadialGlow {
                    cx: 0.22,
                    cy: 0.20,
                    rx: 0.56,
                    ry: 0.56,
                    r: 203.0, // Mauve #cba6f7
                    g: 166.0,
                    b: 247.0,
                    alpha: 0.21,
                },
                RadialGlow {
                    cx: 0.82,
                    cy: 0.78,
                    rx: 0.54,
                    ry: 0.54,
                    r: 116.0, // Sapphire #74c7ec
                    g: 199.0,
                    b: 236.0,
                    alpha: 0.15,
                },
                RadialGlow {
                    cx: 0.74,
                    cy: 0.22,
                    rx: 0.44,
                    ry: 0.44,
                    r: 245.0, // Pink #f5c2e7
                    g: 194.0,
                    b: 231.0,
                    alpha: 0.09,
                },
            ],
            Some((22.0 * dot_scale.max(1.0)).round() as i32),
            [205.0, 214.0, 244.0, 0.04],
        ),
        WallpaperPreset::Custom => (
            [
                fallback_bg.r as f32 * 0.92,
                fallback_bg.g as f32 * 0.92,
                fallback_bg.b as f32 * 0.92,
            ],
            [
                fallback_bg.r as f32,
                fallback_bg.g as f32,
                fallback_bg.b as f32,
            ],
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

    // Precompute reciprocal ellipse radii so inner pixel loop avoids all divisions & sqrt()
    struct GlowInv {
        cx: f32,
        cy: f32,
        inv_rx: f32,
        inv_ry: f32,
        r: f32,
        g: f32,
        b: f32,
        alpha: f32,
    }
    let glow_inv: Vec<GlowInv> = glows
        .iter()
        .map(|g| GlowInv {
            cx: g.cx,
            cy: g.cy,
            inv_rx: 1.0 / g.rx.max(1e-4),
            inv_ry: 1.0 / g.ry.max(1e-4),
            r: g.r,
            g: g.g,
            b: g.b,
            alpha: g.alpha,
        })
        .collect();
    let mut row_glows: Vec<(f32, f32, f32, f32, f32, f32, f32)> =
        Vec::with_capacity(glow_inv.len());

    let data = canvas.as_rgba_bytes_mut();
    for y in 0..h {
        let ny = y as f32 * inv_h;
        let ny_dy_term = ny * dy - min_p;
        let row_off = (y * w * 4) as usize;
        let dot_y = step > 0 && ((y as i32) % step) < dot_r;

        // Hoist vertical ellipse term out of the horizontal pixel loop
        row_glows.clear();
        for g in &glow_inv {
            let gy = (ny - g.cy) * g.inv_ry;
            let gy2 = gy * gy;
            if gy2 < 1.0 {
                row_glows.push((g.cx, g.inv_rx, gy2, g.r, g.g, g.b, g.alpha));
            }
        }

        let mut dot_x = 0i32;
        for x in 0..w {
            let nx = x as f32 * inv_w;
            let t = ((nx * dx + ny_dy_term) * inv_span).clamp(0.0, 1.0);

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

            // Layer soft radial glows using sqrt-free quadratic falloff (1 - d^2)^2
            for &(cx, inv_rx, gy2, gr, gg, gb, ga) in &row_glows {
                let gx = (nx - cx) * inv_rx;
                let d2 = gx * gx + gy2;
                if d2 < 1.0 {
                    let rem = 1.0 - d2;
                    let a = ga * rem * rem;
                    r += (gr - r) * a;
                    g += (gg - g) * a;
                    b += (gb - b) * a;
                }
            }

            // Precision dot-grid pattern without per-pixel integer modulo
            if dot_y && dot_x < dot_r {
                let a = dot_rgba[3];
                r += (dot_rgba[0] - r) * a;
                g += (dot_rgba[1] - g) * a;
                b += (dot_rgba[2] - b) * a;
            }
            if step > 0 {
                dot_x += 1;
                if dot_x == step {
                    dot_x = 0;
                }
            }

            // 4x4 Bayer ordered dither spanning [0, 1) before u8 truncation to eliminate
            // 8-bit gradient banding across shallow dark radial glows while keeping exact
            // integer endpoints (0.0 -> 0, 255.0 -> 255) noise-free.
            const BAYER_4X4: [f32; 16] = [
                0.5 / 16.0,
                8.5 / 16.0,
                2.5 / 16.0,
                10.5 / 16.0,
                12.5 / 16.0,
                4.5 / 16.0,
                14.5 / 16.0,
                6.5 / 16.0,
                3.5 / 16.0,
                11.5 / 16.0,
                1.5 / 16.0,
                9.5 / 16.0,
                15.5 / 16.0,
                7.5 / 16.0,
                13.5 / 16.0,
                5.5 / 16.0,
            ];
            let dither = BAYER_4X4[(((y & 3) << 2) | (x & 3)) as usize];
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
        for id in [
            "slate-carbon",
            "frosted-fluent",
            "crisp-daylight",
            "catppuccin-latte",
            "catppuccin-frappe",
            "catppuccin-macchiato",
            "catppuccin-mocha",
        ] {
            let c = render_theme_wallpaper(128, 72, id, Color::BLACK, Color::WHITE, 1.0)
                .expect("wallpaper canvas");
            assert_eq!(c.width(), 128);
            assert_eq!(c.height(), 72);
            // Must be fully opaque
            assert_eq!(c.as_rgba_bytes()[3], 255);
        }
    }
}
