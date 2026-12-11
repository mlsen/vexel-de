use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use crate::color::Color;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconPixmap {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA8888 pixel data
    pub rgba: Vec<u8>,
}

impl IconPixmap {
    /// Trims transparent outer padding so apps that include internal margins (e.g. 18x18 inside 24x24)
    /// and apps that draw edge-to-edge (e.g. Flameshot, Telegram) share a uniform visual scale.
    pub fn normalize_bounds(&self) -> Self {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.rgba.len() < w * h * 4 {
            return self.clone();
        }
        const ALPHA_THRESHOLD: u8 = 8;
        let mut min_x = w;
        let mut min_y = h;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;

        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                if self.rgba[(row + x) * 4 + 3] > ALPHA_THRESHOLD {
                    found = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        if !found {
            return self.clone();
        }
        let nw = max_x - min_x + 1;
        let nh = max_y - min_y + 1;
        if nw == w && nh == h {
            return self.clone();
        }
        let mut out = Vec::with_capacity(nw * nh * 4);
        for y in min_y..=max_y {
            let start = (y * w + min_x) * 4;
            let end = start + nw * 4;
            out.extend_from_slice(&self.rgba[start..end]);
        }
        Self {
            width: nw as u32,
            height: nh as u32,
            rgba: out,
        }
    }

    /// Mean alpha coverage in `[0.0, 1.0]` used for subtle optical weight compensation
    /// on heavy full-bleed icons vs. lighter symbolic/outlined glyphs.
    pub fn opaque_fill_ratio(&self) -> f32 {
        let pixels = (self.width as usize) * (self.height as usize);
        if pixels == 0 || self.rgba.len() < pixels * 4 {
            return 0.0;
        }
        let sum: u64 = self.rgba[..pixels * 4]
            .chunks_exact(4)
            .map(|px| px[3] as u64)
            .sum();
        (sum as f64 / (pixels as f64 * 255.0)) as f32
    }
}

/// Decodes a PNG file from bytes into straight-alpha RGBA8888 `IconPixmap`.
pub fn decode_png_bytes(bytes: &[u8]) -> Option<IconPixmap> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw.chunks_exact(2) {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };

    Some(IconPixmap {
        width: w,
        height: h,
        rgba,
    })
}

/// Rasterizes an SVG byte slice to straight-alpha RGBA8888 `IconPixmap` at `target_px`.
/// If `symbolic_tint` is provided, `currentColor` is resolved to that color.
pub fn decode_svg_bytes(
    bytes: &[u8],
    target_px: u32,
    symbolic_tint: Option<Color>,
) -> Option<IconPixmap> {
    let target_px = target_px.clamp(16, 256);
    let owned_svg;
    let data: &[u8] = if let Some(c) = symbolic_tint {
        if let Ok(s) = std::str::from_utf8(bytes) {
            let hex = format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
            owned_svg = s.replace("currentColor", &hex);
            owned_svg.as_bytes()
        } else {
            bytes
        }
    } else {
        bytes
    };

    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(data, &opt).ok()?;
    let sz = tree.size();
    if sz.width() <= 0.0 || sz.height() <= 0.0 {
        return None;
    }
    let scale = (target_px as f32 / sz.width()).min(target_px as f32 / sz.height());
    let w = (sz.width() * scale).round().max(1.0) as u32;
    let h = (sz.height() * scale).round().max(1.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)?;
    let tf = resvg::tiny_skia::Transform::from_scale(
        w as f32 / sz.width(),
        h as f32 / sz.height(),
    );
    resvg::render(&tree, tf, &mut pixmap.as_mut());

    // Convert premultiplied RGBA -> straight RGBA
    let premul = pixmap.data();
    let mut rgba = Vec::with_capacity(premul.len());
    for px in premul.chunks_exact(4) {
        let a = px[3];
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            rgba.extend_from_slice(px);
        } else {
            let af = a as f32 / 255.0;
            let r = (px[0] as f32 / af).round().clamp(0.0, 255.0) as u8;
            let g = (px[1] as f32 / af).round().clamp(0.0, 255.0) as u8;
            let b = (px[2] as f32 / af).round().clamp(0.0, 255.0) as u8;
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }

    Some(IconPixmap {
        width: w,
        height: h,
        rgba,
    })
}

/// Loads an icon file (`.png` or `.svg`) from disk and trims transparent outer margins.
pub fn load_icon_file(
    path: &Path,
    target_px: u32,
    symbolic_tint: Option<Color>,
) -> Option<IconPixmap> {
    let bytes = fs::read(path).ok()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let raw = if ext == "svg" || ext == "svgz" {
        decode_svg_bytes(&bytes, target_px, symbolic_tint)?
    } else if ext == "png" {
        decode_png_bytes(&bytes)?
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png_bytes(&bytes)?
    } else if bytes.windows(4).take(128).any(|w| w == b"<svg") {
        decode_svg_bytes(&bytes, target_px, symbolic_tint)?
    } else {
        return None;
    };
    Some(raw.normalize_bounds())
}

fn read_user_gtk_icon_theme() -> Option<String> {
    let home = env::var("HOME").ok()?;
    for rel in [".config/gtk-3.0/settings.ini", ".config/gtk-4.0/settings.ini"] {
        let p = PathBuf::from(&home).join(rel);
        let Ok(content) = fs::read_to_string(&p) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("gtk-icon-theme-name") {
                if let Some((_, val)) = rest.split_once('=') {
                    let name = val.trim().trim_matches('"').trim_matches('\'');
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            }
        }
    }
    None
}

fn xdg_icon_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(home) = env::var("HOME") {
        roots.push(PathBuf::from(&home).join(".local/share/icons"));
        roots.push(PathBuf::from(&home).join(".icons"));
    }
    if let Ok(xdg) = env::var("XDG_DATA_DIRS") {
        for part in xdg.split(':').filter(|s| !s.is_empty()) {
            roots.push(PathBuf::from(part).join("icons"));
        }
    }
    roots.push(PathBuf::from("/usr/share/icons"));
    roots.push(PathBuf::from("/run/current-system/sw/share/icons"));

    let mut dedup = Vec::new();
    for r in roots {
        if r.is_dir() && !dedup.contains(&r) {
            dedup.push(r);
        }
    }
    dedup
}

/// Resolves a Freedesktop icon name (or absolute path) to a `.png` or `.svg` file path.
pub fn resolve_icon_path(
    icon_name: &str,
    extra_theme_path: Option<&str>,
    prefer_dark: bool,
    prefer_panel: bool,
) -> Option<PathBuf> {
    let name = icon_name.trim();
    if name.is_empty() {
        return None;
    }

    // 1. Direct path
    let direct = Path::new(name);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }

    // Strip extension if caller passed e.g. "foo.png"
    let stem = name
        .strip_suffix(".png")
        .or_else(|| name.strip_suffix(".svg"))
        .unwrap_or(name);

    // 2. App-provided SNI IconThemePath
    if let Some(extra) = extra_theme_path.filter(|s| !s.trim().is_empty()) {
        let base = Path::new(extra.trim());
        for cand in [
            base.join(name),
            base.join(format!("{stem}.png")),
            base.join(format!("{stem}.svg")),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
        if let Some(found) = search_theme_dir(base, stem, prefer_panel) {
            return Some(found);
        }
        if let Some(found) = search_theme_dir(&base.join("hicolor"), stem, prefer_panel) {
            return Some(found);
        }
    }

    // 3. System / User XDG Icon Themes
    let mut themes: Vec<String> = Vec::new();
    if let Some(user_theme) = read_user_gtk_icon_theme() {
        themes.push(user_theme);
    }
    let fallbacks: &[&str] = if prefer_dark {
        &[
            "Papirus-Dark",
            "ePapirus-Dark",
            "Papirus",
            "breeze-dark",
            "breeze",
            "Mint-Y",
            "Adwaita",
            "gnome",
            "hicolor",
        ]
    } else {
        &[
            "Papirus-Light",
            "Papirus",
            "ePapirus",
            "breeze",
            "Mint-Y",
            "Adwaita",
            "gnome",
            "hicolor",
        ]
    };
    for &t in fallbacks {
        if !themes.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            themes.push(t.to_string());
        }
    }

    let roots = xdg_icon_roots();
    for theme in &themes {
        for root in &roots {
            let tdir = root.join(theme);
            if tdir.is_dir() {
                if let Some(found) = search_theme_dir(&tdir, stem, prefer_panel) {
                    return Some(found);
                }
            }
        }
    }

    // 4. Flat /usr/share/pixmaps fallback
    for pix_dir in [
        "/usr/share/pixmaps",
        "/run/current-system/sw/share/pixmaps",
    ] {
        let base = Path::new(pix_dir);
        for ext in ["png", "svg"] {
            let cand = base.join(format!("{stem}.{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    None
}

fn search_theme_dir(theme_dir: &Path, stem: &str, prefer_panel: bool) -> Option<PathBuf> {
    if !theme_dir.is_dir() {
        return None;
    }
    let categories: &[&str] = if prefer_panel {
        &["panel", "status", "apps", "actions", "devices", "categories"]
    } else {
        &["apps", "categories", "places", "actions", "devices", "status", "panel"]
    };
    let sizes: &[&str] = &[
        "48x48",
        "32x32",
        "24x24",
        "22x22",
        "64x64",
        "scalable",
        "128x128",
        "16x16",
        "symbolic",
    ];
    let exts = ["png", "svg"];

    // Standard Freedesktop layout: <theme>/<size>/<category>/<name>.<ext>
    for &cat in categories {
        for &sz in sizes {
            let dir = theme_dir.join(sz).join(cat);
            if !dir.is_dir() {
                continue;
            }
            for &ext in &exts {
                let cand = dir.join(format!("{stem}.{ext}"));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    // Alternative layout (e.g. Breeze / Mint-Y): <theme>/<category>/<size>/<name>.<ext>
    let alt_sizes: &[&str] = &["48", "32", "24", "22", "64", "scalable", "16", "symbolic"];
    for &cat in categories {
        let cat_dir = theme_dir.join(cat);
        if !cat_dir.is_dir() {
            continue;
        }
        for &sz in alt_sizes {
            let dir = cat_dir.join(sz);
            if !dir.is_dir() {
                continue;
            }
            for &ext in &exts {
                let cand = dir.join(format!("{stem}.{ext}"));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    None
}

/// Caching Freedesktop icon resolver + rasterizer shared across taskbar, tray, start menu & launcher.
#[derive(Default)]
pub struct IconLoader {
    cache: HashMap<(String, String, bool, bool, u32), Option<IconPixmap>>,
}

impl IconLoader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    pub fn load(
        &mut self,
        icon_name: &str,
        extra_theme_path: Option<&str>,
        prefer_dark: bool,
        prefer_panel: bool,
        target_px: u32,
        symbolic_tint: Color,
    ) -> Option<IconPixmap> {
        let key = (
            icon_name.to_string(),
            extra_theme_path.unwrap_or_default().to_string(),
            prefer_dark,
            prefer_panel,
            target_px,
        );
        if let Some(cached) = self.cache.get(&key) {
            return cached.clone();
        }
        let is_symbolic = icon_name.contains("-symbolic");
        let tint = if is_symbolic {
            Some(symbolic_tint)
        } else {
            None
        };
        let loaded = resolve_icon_path(icon_name, extra_theme_path, prefer_dark, prefer_panel)
            .and_then(|p| load_icon_file(&p, target_px, tint));
        self.cache.insert(key, loaded.clone());
        loaded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_svg_and_trims_transparent_margins() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
            <rect x="8" y="8" width="16" height="16" fill="currentColor"/>
        </svg>"#;
        let pix = decode_svg_bytes(svg, 32, Some(Color::rgba(136, 57, 239, 255)))
            .expect("svg rasterized");
        let trimmed = pix.normalize_bounds();
        assert_eq!((trimmed.width, trimmed.height), (16, 16));
        assert_eq!(&trimmed.rgba[0..4], &[136, 57, 239, 255]);
        assert!((trimmed.opaque_fill_ratio() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn decodes_png_bytes_to_rgba() {
        // Minimal 1x1 red RGBA PNG encoded on the fly
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&[255, 0, 128, 255]).unwrap();
        }
        let pix = decode_png_bytes(&buf).expect("png decoded");
        assert_eq!((pix.width, pix.height), (1, 1));
        assert_eq!(pix.rgba, vec![255, 0, 128, 255]);
    }
}
