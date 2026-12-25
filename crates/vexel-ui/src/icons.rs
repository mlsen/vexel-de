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
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| px[3] as u64)
            .sum();
        (sum as f64 / (pixels as f64 * 255.0)) as f32
    }
}

/// Decodes any PNG (including large screenshots) into a downscaled RGBA thumbnail capped at
/// `max_dim` on its longest edge, returning `(thumbnail, orig_width, orig_height)`.
pub fn decode_png_thumbnail(bytes: &[u8], max_dim: u32) -> Option<(IconPixmap, u32, u32)> {
    let max_dim = max_dim.max(8);
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let hdr = reader.info();
    if hdr.width == 0 || hdr.height == 0 || hdr.width > 8192 || hdr.height > 8192 {
        return None;
    }
    let out_len = reader.output_buffer_size();
    if out_len == 0 || out_len > 8192 * 8192 * 4 {
        return None;
    }
    let mut buf = vec![0u8; out_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(info.buffer_size());
            buf
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw.as_chunks::<2>().0 {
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

    if w <= max_dim && h <= max_dim {
        return Some((
            IconPixmap {
                width: w,
                height: h,
                rgba,
            },
            w,
            h,
        ));
    }

    let scale = (max_dim as f32 / w as f32).min(max_dim as f32 / h as f32);
    let dst_w = ((w as f32 * scale).round() as u32).max(1);
    let dst_h = ((h as f32 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let sy0 = (dy as u64 * h as u64 / dst_h as u64) as u32;
        let sy1 = (((dy + 1) as u64 * h as u64).div_ceil(dst_h as u64) as u32)
            .min(h)
            .max(sy0 + 1);
        for dx in 0..dst_w {
            let sx0 = (dx as u64 * w as u64 / dst_w as u64) as u32;
            let sx1 = (((dx + 1) as u64 * w as u64).div_ceil(dst_w as u64) as u32)
                .min(w)
                .max(sx0 + 1);
            let mut r = 0u64;
            let mut g = 0u64;
            let mut b = 0u64;
            let mut a = 0u64;
            let mut count = 0u64;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let off = ((sy * w + sx) * 4) as usize;
                    let pa = rgba[off + 3] as u64;
                    r += rgba[off] as u64 * pa;
                    g += rgba[off + 1] as u64 * pa;
                    b += rgba[off + 2] as u64 * pa;
                    a += pa;
                    count += 1;
                }
            }
            let dst_off = ((dy * dst_w + dx) * 4) as usize;
            let denom = count.max(1);
            let out_a = (a / denom) as u8;
            if let Some(rv) = r.checked_div(a) {
                out[dst_off] = rv.min(255) as u8;
                out[dst_off + 1] = (g / a).min(255) as u8;
                out[dst_off + 2] = (b / a).min(255) as u8;
            }
            out[dst_off + 3] = out_a;
        }
    }
    Some((
        IconPixmap {
            width: dst_w,
            height: dst_h,
            rgba: out,
        },
        w,
        h,
    ))
}

/// Decodes a PNG file from bytes into straight-alpha RGBA8888 `IconPixmap`.
pub fn decode_png_bytes(bytes: &[u8]) -> Option<IconPixmap> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let hdr = reader.info();
    if hdr.width == 0 || hdr.height == 0 || hdr.width > 1024 || hdr.height > 1024 {
        return None;
    }
    let out_len = reader.output_buffer_size();
    if out_len == 0 || out_len > 1024 * 1024 * 4 {
        return None;
    }
    let mut buf = vec![0u8; out_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }

    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(info.buffer_size());
            buf
        }
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for px in raw.as_chunks::<2>().0 {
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
            // Replace currentColor AND standard Adwaita/Papirus/Breeze/Colloid hardcoded symbolic grays
            // so dark/light symbolic SVGs remain clearly visible on any VEXEL theme.
            owned_svg = s
                .replace("currentColor", &hex)
                .replace("#2e3436", &hex)
                .replace("#2E3436", &hex)
                .replace("#363636", &hex)
                .replace("#474747", &hex)
                .replace("#bebebe", &hex)
                .replace("#BEBEBE", &hex)
                .replace("#dedede", &hex)
                .replace("#DEDEDE", &hex)
                .replace("#dfdfdf", &hex)
                .replace("#DFDFDF", &hex)
                .replace("#555555", &hex);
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
    let tf = resvg::tiny_skia::Transform::from_scale(w as f32 / sz.width(), h as f32 / sz.height());
    resvg::render(&tree, tf, &mut pixmap.as_mut());

    // Convert premultiplied RGBA -> straight RGBA
    let premul = pixmap.data();
    let mut rgba = Vec::with_capacity(premul.len());
    for px in premul.as_chunks::<4>().0 {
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
    let bytes = vexel_protocol::sys::files::read_bounded_resource(path, 16 * 1024 * 1024).ok()?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let raw = if ext == "svg" || ext == "svgz" {
        decode_svg_bytes(&bytes, target_px, symbolic_tint)?
    } else if ext == "png" || bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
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
    for rel in [
        ".config/gtk-3.0/settings.ini",
        ".config/gtk-4.0/settings.ini",
    ] {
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
        let home_path = PathBuf::from(&home);
        roots.push(home_path.join(".local/share/icons"));
        roots.push(home_path.join(".icons"));
        roots.push(home_path.join(".nix-profile/share/icons"));
        roots.push(home_path.join(".local/state/nix/profiles/profile/share/icons"));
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
            "Colloid-Purple-Catppuccin-Dark",
            "Colloid-Catppuccin-Dark",
            "Colloid-Dark",
            "Colloid",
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
            "Colloid-Purple-Catppuccin-Light",
            "Colloid-Catppuccin-Light",
            "Colloid-Light",
            "Colloid",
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

    // 4. Flat pixmaps fallback (including Nix user profiles)
    let mut pix_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(home) = env::var("HOME") {
        let home_path = PathBuf::from(&home);
        pix_dirs.push(home_path.join(".nix-profile/share/pixmaps"));
        pix_dirs.push(home_path.join(".local/state/nix/profiles/profile/share/pixmaps"));
    }
    pix_dirs.push(PathBuf::from("/usr/share/pixmaps"));
    pix_dirs.push(PathBuf::from("/run/current-system/sw/share/pixmaps"));
    for base in pix_dirs {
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
        &[
            "panel",
            "status",
            "apps",
            "actions",
            "devices",
            "categories",
        ]
    } else {
        &[
            "apps",
            "categories",
            "places",
            "mimetypes",
            "actions",
            "devices",
            "status",
            "panel",
        ]
    };
    let sizes: &[&str] = &[
        "48x48", "32x32", "24x24", "22x22", "64x64", "scalable", "128x128", "256x256", "512x512",
        "16x16", "symbolic",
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

    // Alternative layout (e.g. Colloid / Breeze / Mint-Y): <theme>/<category>/<size>/<name>.<ext>
    // Prefer `scalable` before `22` for app icons so Colloid's full-color `apps/scalable/*.svg`
    // wins over monochrome `apps/22/*.svg`.
    let alt_sizes: &[&str] = if prefer_panel {
        &["24", "22", "32", "scalable", "48", "64", "16", "symbolic"]
    } else {
        &["scalable", "64", "48", "32", "24", "22", "16", "symbolic"]
    };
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

fn collect_existing_theme_search_dirs(
    preferred_theme: Option<&str>,
    gtk_theme: Option<&str>,
    roots: &[PathBuf],
    prefer_dark: bool,
    prefer_panel: bool,
) -> Vec<PathBuf> {
    let mut themes: Vec<String> = Vec::new();
    if let Some(pref) = preferred_theme.map(str::trim).filter(|s| !s.is_empty()) {
        themes.push(pref.to_string());
    }
    if let Some(user_theme) = gtk_theme {
        if !themes.iter().any(|x| x.eq_ignore_ascii_case(user_theme)) {
            themes.push(user_theme.to_string());
        }
    }
    let fallbacks: &[&str] = if prefer_dark {
        &[
            "Colloid-Purple-Catppuccin-Dark",
            "Colloid-Catppuccin-Dark",
            "Colloid-Dark",
            "Colloid",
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
            "Colloid-Purple-Catppuccin-Light",
            "Colloid-Catppuccin-Light",
            "Colloid-Light",
            "Colloid",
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

    let categories: &[&str] = if prefer_panel {
        &[
            "panel",
            "status",
            "apps",
            "actions",
            "devices",
            "categories",
        ]
    } else {
        &[
            "apps",
            "categories",
            "places",
            "mimetypes",
            "actions",
            "devices",
            "status",
            "panel",
        ]
    };
    let sizes: &[&str] = &[
        "scalable", "64x64", "48x48", "128x128", "256x256", "512x512", "32x32", "24x24", "22x22",
        "16x16", "symbolic",
    ];
    let alt_sizes: &[&str] = &[
        "scalable", "64", "48", "128", "256", "32", "24", "22", "16", "symbolic",
    ];

    let mut dirs = Vec::new();
    for theme in &themes {
        for root in roots {
            let tdir = root.join(theme);
            if !tdir.is_dir() {
                continue;
            }
            for &cat in categories {
                for &sz in sizes {
                    let dir = tdir.join(sz).join(cat);
                    if dir.is_dir() {
                        dirs.push(dir);
                    }
                }
            }
            for &cat in categories {
                let cat_dir = tdir.join(cat);
                if !cat_dir.is_dir() {
                    continue;
                }
                for &sz in alt_sizes {
                    let dir = cat_dir.join(sz);
                    if dir.is_dir() {
                        dirs.push(dir);
                    }
                }
            }
        }
    }
    if let Ok(home) = env::var("HOME") {
        for rel in [
            ".nix-profile/share/pixmaps",
            ".local/state/nix/profiles/profile/share/pixmaps",
        ] {
            let p = PathBuf::from(&home).join(rel);
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    if let Ok(xdg_dirs) = env::var("XDG_DATA_DIRS") {
        for part in xdg_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            let p = PathBuf::from(part).join("pixmaps");
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for pix_dir in ["/usr/share/pixmaps", "/run/current-system/sw/share/pixmaps"] {
        let p = PathBuf::from(pix_dir);
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

trait IconCacheLookup {
    fn icon_name(&self) -> &str;
    fn extra_theme_path(&self) -> &str;
    fn prefer_dark(&self) -> bool;
    fn prefer_panel(&self) -> bool;
    fn target_px(&self) -> u32;
    fn tint_key(&self) -> Option<[u8; 4]>;
}

impl PartialEq for dyn IconCacheLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.target_px() == other.target_px()
            && self.prefer_dark() == other.prefer_dark()
            && self.prefer_panel() == other.prefer_panel()
            && self.tint_key() == other.tint_key()
            && self.icon_name() == other.icon_name()
            && self.extra_theme_path() == other.extra_theme_path()
    }
}

impl Eq for dyn IconCacheLookup + '_ {}

impl std::hash::Hash for dyn IconCacheLookup + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.icon_name().hash(state);
        self.extra_theme_path().hash(state);
        self.prefer_dark().hash(state);
        self.prefer_panel().hash(state);
        self.target_px().hash(state);
        self.tint_key().hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IconCacheKey {
    icon_name: String,
    extra_theme_path: String,
    prefer_dark: bool,
    prefer_panel: bool,
    target_px: u32,
    tint_key: Option<[u8; 4]>,
}

impl IconCacheLookup for IconCacheKey {
    fn icon_name(&self) -> &str {
        &self.icon_name
    }
    fn extra_theme_path(&self) -> &str {
        &self.extra_theme_path
    }
    fn prefer_dark(&self) -> bool {
        self.prefer_dark
    }
    fn prefer_panel(&self) -> bool {
        self.prefer_panel
    }
    fn target_px(&self) -> u32 {
        self.target_px
    }
    fn tint_key(&self) -> Option<[u8; 4]> {
        self.tint_key
    }
}

impl std::hash::Hash for IconCacheKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.icon_name.as_str().hash(state);
        self.extra_theme_path.as_str().hash(state);
        self.prefer_dark.hash(state);
        self.prefer_panel.hash(state);
        self.target_px.hash(state);
        self.tint_key.hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn IconCacheLookup + 'a> for IconCacheKey {
    fn borrow(&self) -> &(dyn IconCacheLookup + 'a) {
        self
    }
}

struct BorrowedIconKey<'a> {
    icon_name: &'a str,
    extra_theme_path: &'a str,
    prefer_dark: bool,
    prefer_panel: bool,
    target_px: u32,
    tint_key: Option<[u8; 4]>,
}

impl IconCacheLookup for BorrowedIconKey<'_> {
    fn icon_name(&self) -> &str {
        self.icon_name
    }
    fn extra_theme_path(&self) -> &str {
        self.extra_theme_path
    }
    fn prefer_dark(&self) -> bool {
        self.prefer_dark
    }
    fn prefer_panel(&self) -> bool {
        self.prefer_panel
    }
    fn target_px(&self) -> u32 {
        self.target_px
    }
    fn tint_key(&self) -> Option<[u8; 4]> {
        self.tint_key
    }
}

/// Freedesktop icon names of the built-in VEXEL apps, keyed by their Wayland app_id
/// (same names the shell's start menu and taskbar use).
pub fn builtin_app_icon_name(app_id: &str) -> Option<&'static str> {
    let id = app_id.trim().to_ascii_lowercase();
    let short = id.strip_prefix("vexel-").unwrap_or(&id);
    Some(match short {
        "term" => "utilities-terminal",
        "files" => "system-file-manager",
        "view" => "image-x-generic",
        "taskmgr" => "utilities-system-monitor",
        "settings" => "preferences-system",
        "shot" => "applets-screenshooter",
        "clip" => "edit-paste",
        "edit" => "accessories-text-editor",
        "store" => "system-software-install",
        "disk" => "drive-harddisk",
        _ => return None,
    })
}

fn xdg_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = env::var("HOME") {
        let home_path = PathBuf::from(&home);
        dirs.push(home_path.join(".local/share/applications"));
        dirs.push(home_path.join(".nix-profile/share/applications"));
        dirs.push(home_path.join(".local/state/nix/profiles/profile/share/applications"));
    }
    if let Ok(xdg) = env::var("XDG_DATA_DIRS") {
        for part in xdg.split(':').filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(part).join("applications"));
        }
    }
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs.push(PathBuf::from("/run/current-system/sw/share/applications"));
    dirs
}

/// Reads `Icon=` from the `[Desktop Entry]` group of a `.desktop` file.
fn desktop_entry_icon(contents: &str) -> Option<String> {
    let mut in_entry = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if in_entry {
            if let Some(v) = line.strip_prefix("Icon=") {
                let v = v.trim();
                return (!v.is_empty()).then(|| v.to_string());
            }
        }
    }
    None
}

/// Resolves the icon name for a window's app_id: built-in VEXEL apps first, then the
/// matching `<app_id>.desktop` entry's `Icon=`, else the app_id itself (many apps ship an
/// icon named after their app_id, e.g. `firefox`).
pub fn app_icon_name(app_id: &str) -> Option<String> {
    let id = app_id.trim();
    if id.is_empty() {
        return None;
    }
    if let Some(name) = builtin_app_icon_name(id) {
        return Some(name.to_string());
    }
    let lower = id.to_ascii_lowercase();
    for dir in xdg_application_dirs() {
        for stem in [id, lower.as_str()] {
            if let Ok(contents) =
                vexel_protocol::sys::files::read_desktop_entry(&dir.join(format!("{stem}.desktop")))
            {
                if let Some(icon) = desktop_entry_icon(&contents) {
                    return Some(icon);
                }
            }
        }
    }
    Some(id.to_string())
}

/// Caching Freedesktop icon resolver + rasterizer shared across taskbar, tray, start menu & launcher.
#[derive(Default)]
pub struct IconLoader {
    cache: HashMap<IconCacheKey, Option<IconPixmap>>,
    /// Cached pre-filtered existing icon directories per `(prefer_dark, prefer_panel)` so
    /// lookups never re-read GTK settings or `stat()` thousands of non-existent theme paths.
    dir_index: HashMap<(bool, bool), Vec<PathBuf>>,
    preferred_theme: Option<String>,
    gtk_theme_cached: Option<Option<String>>,
    icon_roots_cached: Option<Vec<PathBuf>>,
}

impl IconLoader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the active VEXEL theme's preferred Freedesktop icon theme (takes precedence over
    /// host GTK `settings.ini` so theme switches take effect immediately, including in nested mode).
    pub fn set_preferred_theme(&mut self, theme: Option<String>) {
        let normalized = theme
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if self.preferred_theme != normalized {
            self.preferred_theme = normalized;
            self.clear_cache();
        }
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.dir_index.clear();
        self.gtk_theme_cached = None;
        self.icon_roots_cached = None;
    }

    fn resolve_cached_path(
        &mut self,
        icon_name: &str,
        extra_theme_path: Option<&str>,
        prefer_dark: bool,
        prefer_panel: bool,
    ) -> Option<PathBuf> {
        let name = icon_name.trim();
        if name.is_empty() {
            return None;
        }
        let direct = Path::new(name);
        if direct.is_absolute() && direct.is_file() {
            return Some(direct.to_path_buf());
        }
        let stem = name
            .strip_suffix(".png")
            .or_else(|| name.strip_suffix(".svg"))
            .unwrap_or(name);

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

        let preferred = self.preferred_theme.as_deref();
        let gtk_theme = self
            .gtk_theme_cached
            .get_or_insert_with(read_user_gtk_icon_theme)
            .as_deref();
        let roots = self.icon_roots_cached.get_or_insert_with(xdg_icon_roots);
        let dirs = self
            .dir_index
            .entry((prefer_dark, prefer_panel))
            .or_insert_with(|| {
                collect_existing_theme_search_dirs(
                    preferred,
                    gtk_theme,
                    roots,
                    prefer_dark,
                    prefer_panel,
                )
            });

        let png_name = format!("{stem}.png");
        let svg_name = format!("{stem}.svg");
        for dir in &*dirs {
            let p_png = dir.join(&png_name);
            if p_png.is_file() {
                return Some(p_png);
            }
            let p_svg = dir.join(&svg_name);
            if p_svg.is_file() {
                return Some(p_svg);
            }
        }
        None
    }

    /// Loads (or retrieves from cache) an icon and returns a borrowed reference without cloning pixel data.
    pub fn load_ref(
        &mut self,
        icon_name: &str,
        extra_theme_path: Option<&str>,
        prefer_dark: bool,
        prefer_panel: bool,
        target_px: u32,
        symbolic_tint: Color,
    ) -> Option<&IconPixmap> {
        let is_symbolic = icon_name.contains("-symbolic");
        let tint_key = if is_symbolic {
            Some([
                symbolic_tint.r,
                symbolic_tint.g,
                symbolic_tint.b,
                symbolic_tint.a,
            ])
        } else {
            None
        };
        let extra = extra_theme_path.unwrap_or_default();
        let borrowed = BorrowedIconKey {
            icon_name,
            extra_theme_path: extra,
            prefer_dark,
            prefer_panel,
            target_px,
            tint_key,
        };
        if !self.cache.contains_key(&borrowed as &dyn IconCacheLookup) {
            if self.cache.len() >= 512 {
                self.cache.clear();
            }
            let tint = if is_symbolic {
                Some(symbolic_tint)
            } else {
                None
            };
            let loaded = self
                .resolve_cached_path(icon_name, extra_theme_path, prefer_dark, prefer_panel)
                .and_then(|p| load_icon_file(&p, target_px, tint));
            let key = IconCacheKey {
                icon_name: icon_name.to_string(),
                extra_theme_path: extra.to_string(),
                prefer_dark,
                prefer_panel,
                target_px,
                tint_key,
            };
            self.cache.insert(key, loaded);
        }
        self.cache
            .get(&borrowed as &dyn IconCacheLookup)
            .and_then(|opt| opt.as_ref())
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
        self.load_ref(
            icon_name,
            extra_theme_path,
            prefer_dark,
            prefer_panel,
            target_px,
            symbolic_tint,
        )
        .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_builtin_and_desktop_entry_icon_names() {
        assert_eq!(
            builtin_app_icon_name("vexel-files"),
            Some("system-file-manager")
        );
        assert_eq!(
            builtin_app_icon_name("VEXEL-Term"),
            Some("utilities-terminal")
        );
        assert_eq!(builtin_app_icon_name("firefox"), None);
        let entry = "[Desktop Entry]\nName=X\nIcon=foo-bar\n[Desktop Action new]\nIcon=other\n";
        assert_eq!(desktop_entry_icon(entry), Some("foo-bar".into()));
        let action_only = "[Desktop Action new]\nIcon=other\n[Desktop Entry]\nName=X\n";
        assert_eq!(desktop_entry_icon(action_only), None);
    }

    #[test]
    fn renders_raster_images_embedded_in_svg() {
        // Many hicolor app icons are an SVG wrapper around a PNG.
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 16 16">
            <image width="16" height="16" xlink:href="data:image/png;base64,{}"/></svg>"#,
            "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII="
        );
        let pix = decode_svg_bytes(svg.as_bytes(), 16, None).expect("svg rasterized");
        let mid = ((8 * pix.width + 8) * 4) as usize;
        assert_eq!(&pix.rgba[mid..mid + 4], &[255, 0, 0, 255]);
    }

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

        // Colloid dark/light symbolic colors (#dedede / #363636) also tint cleanly
        let colloid_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
            <rect x="2" y="2" width="12" height="12" fill="#dedede"/>
        </svg>"##;
        let tinted = decode_svg_bytes(colloid_svg, 16, Some(Color::rgba(205, 214, 244, 255)))
            .expect("colloid svg rasterized")
            .normalize_bounds();
        assert_eq!(&tinted.rgba[0..4], &[205, 214, 244, 255]);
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
