use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::render_elements_from_surface_tree,
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    input::pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    utils::{IsAlive, Logical, Point, Scale, Transform},
    wayland::compositor::with_states,
};
use vexel_ui::{Canvas, Color};

use crate::decorations::{ResizeEdges, VexelRenderElement};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorShape {
    Default,
    Pointer,
    Text,
    Grab,
    Grabbing,
    EwResize,
    NsResize,
    NwseResize,
    NeswResize,
    Move,
    Crosshair,
    Wait,
    NotAllowed,
}

impl CursorShape {
    pub fn from_icon(icon: CursorIcon) -> Self {
        match icon {
            CursorIcon::Pointer => Self::Pointer,
            CursorIcon::Text | CursorIcon::VerticalText => Self::Text,
            CursorIcon::Grab => Self::Grab,
            CursorIcon::Grabbing => Self::Grabbing,
            CursorIcon::EResize
            | CursorIcon::WResize
            | CursorIcon::EwResize
            | CursorIcon::ColResize => Self::EwResize,
            CursorIcon::NResize
            | CursorIcon::SResize
            | CursorIcon::NsResize
            | CursorIcon::RowResize => Self::NsResize,
            CursorIcon::NwResize | CursorIcon::SeResize | CursorIcon::NwseResize => {
                Self::NwseResize
            }
            CursorIcon::NeResize | CursorIcon::SwResize | CursorIcon::NeswResize => {
                Self::NeswResize
            }
            CursorIcon::Move | CursorIcon::AllScroll => Self::Move,
            CursorIcon::Crosshair | CursorIcon::Cell => Self::Crosshair,
            CursorIcon::Wait | CursorIcon::Progress => Self::Wait,
            CursorIcon::NotAllowed | CursorIcon::NoDrop => Self::NotAllowed,
            _ => Self::Default,
        }
    }
}

pub fn cursor_icon_for_resize_edges(edges: ResizeEdges) -> CursorIcon {
    match (edges.top, edges.bottom, edges.left, edges.right) {
        (true, false, true, false) | (false, true, false, true) => CursorIcon::NwseResize,
        (true, false, false, true) | (false, true, true, false) => CursorIcon::NeswResize,
        (true, _, false, false) | (_, true, false, false) => CursorIcon::NsResize,
        (false, false, true, _) | (false, false, _, true) => CursorIcon::EwResize,
        _ => CursorIcon::Default,
    }
}

struct CachedCursor {
    buffer: MemoryRenderBuffer,
    hotspot: Point<f64, Logical>,
}

use std::sync::atomic::{AtomicU64, Ordering};

static CURSOR_THEME_GEN: AtomicU64 = AtomicU64::new(1);

/// Notifies all `CursorAtlas` instances that `XCURSOR_THEME` has changed so they avoid
/// locking/allocating `env::var("XCURSOR_THEME")` on every single rendered frame.
pub fn notify_cursor_theme_changed() {
    CURSOR_THEME_GEN.fetch_add(1, Ordering::Release);
}

#[derive(Default)]
pub struct CursorAtlas {
    cache: HashMap<(CursorShape, i32), CachedCursor>,
    loaded_theme: String,
    theme_gen: u64,
}

impl CursorAtlas {
    pub fn new() -> Self {
        let mut atlas = Self {
            cache: HashMap::new(),
            loaded_theme: env::var("XCURSOR_THEME").unwrap_or_default(),
            theme_gen: CURSOR_THEME_GEN.load(Ordering::Acquire),
        };
        // Pre-warm default arrow at 1x and 2x so frame 0 has zero rasterization overhead
        atlas.get_or_build(CursorShape::Default, 1);
        atlas.get_or_build(CursorShape::Default, 2);
        atlas
    }

    fn get_or_build(&mut self, shape: CursorShape, scale_int: i32) -> &CachedCursor {
        let gen = CURSOR_THEME_GEN.load(Ordering::Acquire);
        if self.theme_gen != gen {
            self.theme_gen = gen;
            let active_theme = env::var("XCURSOR_THEME").unwrap_or_default();
            if self.loaded_theme != active_theme {
                self.cache.clear();
                self.loaded_theme = active_theme;
            }
        }
        let s = scale_int.clamp(1, 3);
        self.cache
            .entry((shape, s))
            .or_insert_with(|| load_system_xcursor(shape, s).unwrap_or_else(|| build_cursor(shape)))
    }

    /// Pushes the active cursor (WM override, client surface cursor, or named shape)
    /// into `out` in front-to-back order.
    #[allow(clippy::too_many_arguments)]
    pub fn push_active_cursor(
        &mut self,
        out: &mut Vec<VexelRenderElement>,
        renderer: &mut GlesRenderer,
        status: &CursorImageStatus,
        wm_override: Option<CursorIcon>,
        local_pointer: Point<f64, Logical>,
        scale: Scale<f64>,
        use_hw_cursor_hint: bool,
    ) {
        let kind = if use_hw_cursor_hint {
            Kind::Cursor
        } else {
            Kind::Unspecified
        };
        let scale_int = scale.x.ceil().clamp(1.0, 3.0) as i32;

        // 1. WM interaction override (resize edges, snap divider, active window drag, titlebar button)
        if let Some(icon) = wm_override {
            let shape = CursorShape::from_icon(icon);
            let cached = self.get_or_build(shape, scale_int);
            let loc = (local_pointer - cached.hotspot)
                .to_physical_precise_round::<_, i32>(scale)
                .to_f64();
            if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc,
                &cached.buffer,
                None,
                None,
                None,
                kind,
            ) {
                out.push(VexelRenderElement::Memory(elem));
            }
            return;
        }

        // 2. Client-requested cursor state (wl_pointer.set_cursor / wp-cursor-shape-v1)
        match status {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) if surface.alive() => {
                let hotspot = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<Mutex<CursorImageAttributes>>()
                        .and_then(|m| m.lock().ok())
                        .map(|a| a.hotspot)
                        .unwrap_or_default()
                });
                let loc = (local_pointer - hotspot.to_f64()).to_physical_precise_round(scale);
                let elems: Vec<VexelRenderElement> =
                    render_elements_from_surface_tree(renderer, surface, loc, scale, 1.0, kind);
                if !elems.is_empty() {
                    out.extend(elems);
                    return;
                }
                // Surface had no committed buffer yet -> fall back to default arrow
                let cached = self.get_or_build(CursorShape::Default, scale_int);
                let loc = (local_pointer - cached.hotspot)
                    .to_physical_precise_round::<_, i32>(scale)
                    .to_f64();
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc,
                    &cached.buffer,
                    None,
                    None,
                    None,
                    kind,
                ) {
                    out.push(VexelRenderElement::Memory(elem));
                }
            }
            CursorImageStatus::Named(icon) => {
                let shape = CursorShape::from_icon(*icon);
                let cached = self.get_or_build(shape, scale_int);
                let loc = (local_pointer - cached.hotspot)
                    .to_physical_precise_round::<_, i32>(scale)
                    .to_f64();
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc,
                    &cached.buffer,
                    None,
                    None,
                    None,
                    kind,
                ) {
                    out.push(VexelRenderElement::Memory(elem));
                }
            }
            _ => {
                let cached = self.get_or_build(CursorShape::Default, scale_int);
                let loc = (local_pointer - cached.hotspot)
                    .to_physical_precise_round::<_, i32>(scale)
                    .to_f64();
                if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc,
                    &cached.buffer,
                    None,
                    None,
                    None,
                    kind,
                ) {
                    out.push(VexelRenderElement::Memory(elem));
                }
            }
        }
    }
}

fn xcursor_names(shape: CursorShape) -> &'static [&'static str] {
    match shape {
        CursorShape::Default => &["left_ptr", "default", "arrow"],
        CursorShape::Pointer => &["pointer", "hand2", "hand1"],
        CursorShape::Text => &["xterm", "text", "ibeam"],
        CursorShape::Grab => &["grab", "openhand", "hand1"],
        CursorShape::Grabbing => &["grabbing", "closedhand", "dnd-move"],
        CursorShape::EwResize => &["ew-resize", "sb_h_double_arrow", "size_hor", "col-resize"],
        CursorShape::NsResize => &["ns-resize", "sb_v_double_arrow", "size_ver", "row-resize"],
        CursorShape::NwseResize => &["nwse-resize", "size_fdiag", "bd_double_arrow"],
        CursorShape::NeswResize => &["nesw-resize", "size_bdiag", "fd_double_arrow"],
        CursorShape::Move => &["move", "fleur", "all-scroll"],
        CursorShape::Crosshair => &["crosshair", "cross", "tcross"],
        CursorShape::Wait => &["watch", "wait", "left_ptr_watch"],
        CursorShape::NotAllowed => &["not-allowed", "crossed_circle", "no-drop"],
    }
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn parse_xcursor_bytes(bytes: &[u8], preferred_px: u32, logical_size: u32) -> Option<CachedCursor> {
    if bytes.len() < 16 || &bytes[0..4] != b"Xcur" {
        return None;
    }
    let header_len = read_u32_le(bytes, 4)? as usize;
    let ntoc = read_u32_le(bytes, 12)? as usize;
    const TYPE_IMAGE: u32 = 0xfffd_0002;

    let mut best_pos: Option<(u32, usize)> = None;
    for i in 0..ntoc.min(512) {
        let toc_off = header_len + i * 12;
        let Some(ctype) = read_u32_le(bytes, toc_off) else {
            break;
        };
        if ctype != TYPE_IMAGE {
            continue;
        }
        let subtype = read_u32_le(bytes, toc_off + 4)?;
        let pos = read_u32_le(bytes, toc_off + 8)? as usize;
        let diff = subtype.abs_diff(preferred_px);
        if best_pos.map(|(bd, _)| diff < bd).unwrap_or(true) {
            best_pos = Some((diff, pos));
        }
    }

    let (_, pos) = best_pos?;
    if pos + 36 > bytes.len() {
        return None;
    }
    let img_hdr = read_u32_le(bytes, pos)? as usize;
    let nominal = read_u32_le(bytes, pos + 8)?;
    let w = read_u32_le(bytes, pos + 16)?;
    let h = read_u32_le(bytes, pos + 20)?;
    let xhot = read_u32_le(bytes, pos + 24)?;
    let yhot = read_u32_le(bytes, pos + 28)?;
    if w == 0 || h == 0 || w > 256 || h > 256 || img_hdr < 36 {
        return None;
    }
    let px_start = pos + img_hdr;
    let px_len = (w as usize) * (h as usize) * 4;
    let src = bytes.get(px_start..px_start + px_len)?;

    // XCursor pixels are premultiplied ARGB8888 (little-endian BGRA) -> swap B & R for Abgr8888 (RGBA)
    let mut rgba = vec![0u8; px_len];
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }

    // Use XCursor's `nominal` size (not the padded canvas `w`/`h`) for buffer scale so themes with
    // larger drop-shadow canvases like Catppuccin (nominal=48 inside a 64x64 image) render at the
    // exact same visual size as Bibata/Adwaita (nominal=48 inside a 48x48 image).
    let base_logical = logical_size.max(16) as f64;
    let eff_nominal = if nominal > 0 { nominal } else { w.max(h) };
    let buf_scale = ((eff_nominal as f64 / base_logical).round() as i32).clamp(1, 4);
    let buffer = MemoryRenderBuffer::from_slice(
        &rgba,
        Fourcc::Abgr8888,
        (w as i32, h as i32),
        buf_scale,
        Transform::Normal,
        None,
    );
    Some(CachedCursor {
        buffer,
        hotspot: Point::from((
            xhot as f64 / buf_scale as f64,
            yhot as f64 / buf_scale as f64,
        )),
    })
}

fn load_system_xcursor(shape: CursorShape, scale_int: i32) -> Option<CachedCursor> {
    let logical_size: u32 = env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map(|s| s.clamp(16, 64))
        .unwrap_or(24);
    let target_px = (logical_size * (scale_int.clamp(1, 3) as u32)).clamp(16, 128);

    let mut themes: Vec<String> = Vec::new();
    if let Ok(t) = env::var("XCURSOR_THEME") {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            themes.push(trimmed.to_string());
        }
    }
    for fallback in [
        "Bibata-Modern-Classic",
        "catppuccin-mocha-mauve-cursors",
        "catppuccin-mocha-dark-cursors",
        "Adwaita",
        "Breeze",
        "breeze_cursors",
        "default",
    ] {
        if !themes.iter().any(|x| x.eq_ignore_ascii_case(fallback)) {
            themes.push(fallback.to_string());
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(home) = env::var("HOME") {
        roots.push(PathBuf::from(&home).join(".icons"));
        roots.push(PathBuf::from(&home).join(".local/share/icons"));
    }
    if let Ok(xdg_dirs) = env::var("XDG_DATA_DIRS") {
        for part in xdg_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            roots.push(PathBuf::from(part).join("icons"));
        }
    }
    roots.push(PathBuf::from("/run/current-system/sw/share/icons"));
    roots.push(PathBuf::from("/usr/share/icons"));

    let names = xcursor_names(shape);
    for theme in &themes {
        for root in &roots {
            let cur_dir = root.join(theme).join("cursors");
            if !Path::new(&cur_dir).is_dir() {
                continue;
            }
            for &name in names {
                let p = cur_dir.join(name);
                if let Ok(bytes) = fs::read(&p) {
                    if let Some(cur) = parse_xcursor_bytes(&bytes, target_px, logical_size) {
                        return Some(cur);
                    }
                }
            }
        }
    }
    None
}

fn build_cursor(shape: CursorShape) -> CachedCursor {
    const S: i32 = 2;
    let outline = Color::rgba(14, 17, 24, 255);
    let fill = Color::rgba(248, 250, 255, 255);
    let accent = Color::rgba(76, 139, 245, 255);
    let err = Color::rgba(229, 91, 105, 255);

    let (log_w, log_h, hotspot) = match shape {
        CursorShape::Default => (18, 22, Point::from((0.0, 0.0))),
        CursorShape::Pointer => (20, 22, Point::from((5.0, 1.0))),
        CursorShape::Text => (14, 22, Point::from((7.0, 11.0))),
        CursorShape::Grab | CursorShape::Grabbing => (22, 22, Point::from((11.0, 11.0))),
        CursorShape::EwResize => (24, 14, Point::from((12.0, 7.0))),
        CursorShape::NsResize => (14, 24, Point::from((7.0, 12.0))),
        CursorShape::NwseResize | CursorShape::NeswResize => (22, 22, Point::from((11.0, 11.0))),
        CursorShape::Move => (24, 24, Point::from((12.0, 12.0))),
        CursorShape::Crosshair => (22, 22, Point::from((11.0, 11.0))),
        CursorShape::Wait => (22, 22, Point::from((11.0, 11.0))),
        CursorShape::NotAllowed => (22, 22, Point::from((11.0, 11.0))),
    };

    let w = (log_w * S) as u32;
    let h = (log_h * S) as u32;
    let mut canvas = Canvas::new(w, h).expect("cursor canvas");
    canvas.clear(Color::TRANSPARENT);

    let px = |c: &mut Canvas, x: i32, y: i32, rw: i32, rh: i32, col: Color| {
        c.fill_rect_fast(x * S, y * S, rw * S, rh * S, col);
    };

    match shape {
        CursorShape::Default => {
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
            for (ry, &(x0, x1)) in rows.iter().enumerate() {
                let y = ry as i32;
                px(&mut canvas, x0, y, x1 - x0 + 1, 1, outline);
                if x1 - x0 >= 2 && ry > 1 && ry + 2 < rows.len() {
                    px(&mut canvas, x0 + 1, y, x1 - x0 - 1, 1, fill);
                }
            }
        }
        CursorShape::Pointer => {
            // Crisp pointing hand cursor
            // Index finger
            px(&mut canvas, 4, 0, 4, 11, outline);
            px(&mut canvas, 5, 1, 2, 10, fill);
            // Palm & remaining fingers
            px(&mut canvas, 7, 5, 9, 9, outline);
            px(&mut canvas, 8, 6, 7, 7, fill);
            // Thumb on left
            px(&mut canvas, 1, 8, 5, 5, outline);
            px(&mut canvas, 2, 9, 4, 3, fill);
            // Lower palm & wrist
            px(&mut canvas, 3, 12, 12, 7, outline);
            px(&mut canvas, 4, 12, 10, 6, fill);
            // Finger separator hints
            px(&mut canvas, 10, 6, 1, 4, outline);
            px(&mut canvas, 13, 7, 1, 4, outline);
        }
        CursorShape::Text => {
            // I-beam cursor with crisp serifs
            px(&mut canvas, 2, 1, 10, 3, outline);
            px(&mut canvas, 3, 2, 8, 1, fill);
            px(&mut canvas, 5, 3, 4, 16, outline);
            px(&mut canvas, 6, 3, 2, 16, fill);
            px(&mut canvas, 2, 18, 10, 3, outline);
            px(&mut canvas, 3, 19, 8, 1, fill);
        }
        CursorShape::Grab | CursorShape::Grabbing => {
            let compact = shape == CursorShape::Grabbing;
            let top = if compact { 6 } else { 3 };
            // Open or closed hand silhouette
            px(&mut canvas, 4, top, 14, 14 - (top - 3), outline);
            px(&mut canvas, 5, top + 1, 12, 12 - (top - 3), fill);
            px(&mut canvas, 2, top + 4, 4, 7, outline);
            px(&mut canvas, 3, top + 5, 3, 5, fill);
            for fx in [8, 11, 14] {
                px(
                    &mut canvas,
                    fx,
                    top + 1,
                    1,
                    if compact { 3 } else { 5 },
                    outline,
                );
            }
        }
        CursorShape::EwResize => {
            // Horizontal double-headed arrow <->
            px(&mut canvas, 5, 5, 14, 4, outline);
            px(&mut canvas, 5, 6, 14, 2, fill);
            // Left head
            for d in 0..=5 {
                px(&mut canvas, 1 + d, 7 - d, 1, 2 * d + 1, outline);
                if d > 1 {
                    px(&mut canvas, 1 + d, 8 - d, 1, 2 * d - 1, fill);
                }
            }
            // Right head
            for d in 0..=5 {
                px(&mut canvas, 22 - d, 7 - d, 1, 2 * d + 1, outline);
                if d > 1 {
                    px(&mut canvas, 22 - d, 8 - d, 1, 2 * d - 1, fill);
                }
            }
            px(&mut canvas, 6, 6, 12, 2, fill);
        }
        CursorShape::NsResize => {
            // Vertical double-headed arrow
            px(&mut canvas, 5, 5, 4, 14, outline);
            px(&mut canvas, 6, 5, 2, 14, fill);
            // Top head
            for d in 0..=5 {
                px(&mut canvas, 7 - d, 1 + d, 2 * d + 1, 1, outline);
                if d > 1 {
                    px(&mut canvas, 8 - d, 1 + d, 2 * d - 1, 1, fill);
                }
            }
            // Bottom head
            for d in 0..=5 {
                px(&mut canvas, 7 - d, 22 - d, 2 * d + 1, 1, outline);
                if d > 1 {
                    px(&mut canvas, 8 - d, 22 - d, 2 * d - 1, 1, fill);
                }
            }
            px(&mut canvas, 6, 6, 2, 12, fill);
        }
        CursorShape::NwseResize => {
            // Diagonal NW <-> SE
            for i in 3..=18 {
                px(&mut canvas, i - 1, i - 1, 4, 4, outline);
            }
            // NW corner head
            px(&mut canvas, 2, 2, 8, 3, outline);
            px(&mut canvas, 2, 2, 3, 8, outline);
            // SE corner head
            px(&mut canvas, 12, 17, 8, 3, outline);
            px(&mut canvas, 17, 12, 3, 8, outline);
            // White fill
            for i in 4..=17 {
                px(&mut canvas, i, i, 2, 2, fill);
            }
            px(&mut canvas, 3, 3, 6, 1, fill);
            px(&mut canvas, 3, 3, 1, 6, fill);
            px(&mut canvas, 13, 18, 6, 1, fill);
            px(&mut canvas, 18, 13, 1, 6, fill);
        }
        CursorShape::NeswResize => {
            // Diagonal NE <-> SW
            for i in 3..=18 {
                let x = 21 - i;
                px(&mut canvas, x - 2, i - 1, 4, 4, outline);
            }
            // NE corner head
            px(&mut canvas, 12, 2, 8, 3, outline);
            px(&mut canvas, 17, 2, 3, 8, outline);
            // SW corner head
            px(&mut canvas, 2, 17, 8, 3, outline);
            px(&mut canvas, 2, 12, 3, 8, outline);
            // White fill
            for i in 4..=17 {
                let x = 20 - i;
                px(&mut canvas, x, i, 2, 2, fill);
            }
            px(&mut canvas, 13, 3, 6, 1, fill);
            px(&mut canvas, 18, 3, 1, 6, fill);
            px(&mut canvas, 3, 18, 6, 1, fill);
            px(&mut canvas, 3, 13, 1, 6, fill);
        }
        CursorShape::Move => {
            // 4-way move cross
            px(&mut canvas, 10, 2, 4, 20, outline);
            px(&mut canvas, 2, 10, 20, 4, outline);
            for d in 0..=4 {
                px(&mut canvas, 12 - d, 1 + d, 2 * d + 1, 1, outline);
                px(&mut canvas, 12 - d, 22 - d, 2 * d + 1, 1, outline);
                px(&mut canvas, 1 + d, 12 - d, 1, 2 * d + 1, outline);
                px(&mut canvas, 22 - d, 12 - d, 1, 2 * d + 1, outline);
            }
            px(&mut canvas, 11, 3, 2, 18, fill);
            px(&mut canvas, 3, 11, 18, 2, fill);
        }
        CursorShape::Crosshair => {
            px(&mut canvas, 9, 1, 4, 20, outline);
            px(&mut canvas, 1, 9, 20, 4, outline);
            px(&mut canvas, 10, 2, 2, 18, fill);
            px(&mut canvas, 2, 10, 18, 2, fill);
        }
        CursorShape::Wait => {
            canvas.fill_rounded_rect(
                4.0,
                4.0,
                (w - 8) as f32,
                (h - 8) as f32,
                (w as f32) * 0.45,
                outline,
            );
            canvas.fill_rounded_rect(
                7.0,
                7.0,
                (w - 14) as f32,
                (h - 14) as f32,
                (w as f32) * 0.38,
                accent,
            );
            canvas.fill_rounded_rect(
                12.0,
                12.0,
                (w - 24) as f32,
                (h - 24) as f32,
                (w as f32) * 0.25,
                fill,
            );
        }
        CursorShape::NotAllowed => {
            canvas.fill_rounded_rect(
                4.0,
                4.0,
                (w - 8) as f32,
                (h - 8) as f32,
                (w as f32) * 0.45,
                outline,
            );
            canvas.fill_rounded_rect(
                7.0,
                7.0,
                (w - 14) as f32,
                (h - 14) as f32,
                (w as f32) * 0.38,
                err,
            );
            canvas.fill_rounded_rect(
                12.0,
                12.0,
                (w - 24) as f32,
                (h - 24) as f32,
                (w as f32) * 0.25,
                fill,
            );
            for i in 5..=16 {
                px(&mut canvas, i, i, 2, 2, err);
            }
        }
    }

    let buffer = MemoryRenderBuffer::from_slice(
        canvas.as_rgba_bytes(),
        Fourcc::Abgr8888,
        (w as i32, h as i32),
        S,
        Transform::Normal,
        None,
    );
    CachedCursor { buffer, hotspot }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_resize_edges_and_cursor_icons() {
        assert_eq!(
            cursor_icon_for_resize_edges(ResizeEdges {
                top: true,
                left: true,
                ..Default::default()
            }),
            CursorIcon::NwseResize
        );
        assert_eq!(
            cursor_icon_for_resize_edges(ResizeEdges {
                top: true,
                right: true,
                ..Default::default()
            }),
            CursorIcon::NeswResize
        );
        assert_eq!(
            cursor_icon_for_resize_edges(ResizeEdges {
                left: true,
                ..Default::default()
            }),
            CursorIcon::EwResize
        );
        assert_eq!(CursorShape::from_icon(CursorIcon::Text), CursorShape::Text);
        assert_eq!(
            CursorShape::from_icon(CursorIcon::Pointer),
            CursorShape::Pointer
        );

        // Ensure every cursor shape rasterizes cleanly without panicking
        let mut atlas = CursorAtlas::new();
        for icon in [
            CursorIcon::Default,
            CursorIcon::Pointer,
            CursorIcon::Text,
            CursorIcon::Grab,
            CursorIcon::Grabbing,
            CursorIcon::EwResize,
            CursorIcon::NsResize,
            CursorIcon::NwseResize,
            CursorIcon::NeswResize,
            CursorIcon::Move,
            CursorIcon::Crosshair,
            CursorIcon::Wait,
            CursorIcon::NotAllowed,
        ] {
            let _ = atlas.get_or_build(CursorShape::from_icon(icon), 2);
        }
    }

    #[test]
    fn padded_xcursor_scales_by_nominal_not_canvas_dimensions() {
        // Construct a minimal XCursor file matching Catppuccin's layout: nominal=48, img=64x64, hot=(4,4)
        let w = 64u32;
        let h = 64u32;
        let nominal = 48u32;
        let header_len = 16u32;
        let toc_pos = header_len + 12; // 1 TOC entry (12 bytes)
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"Xcur");
        bytes.extend_from_slice(&header_len.to_le_bytes());
        bytes.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version
        bytes.extend_from_slice(&1u32.to_le_bytes()); // ntoc
                                                      // TOC entry
        bytes.extend_from_slice(&0xfffd_0002u32.to_le_bytes()); // TYPE_IMAGE
        bytes.extend_from_slice(&nominal.to_le_bytes()); // subtype
        bytes.extend_from_slice(&toc_pos.to_le_bytes()); // position
                                                         // Image chunk header (36 bytes)
        bytes.extend_from_slice(&36u32.to_le_bytes()); // img header len
        bytes.extend_from_slice(&0xfffd_0002u32.to_le_bytes()); // type
        bytes.extend_from_slice(&nominal.to_le_bytes()); // subtype / nominal
        bytes.extend_from_slice(&1u32.to_le_bytes()); // version
        bytes.extend_from_slice(&w.to_le_bytes());
        bytes.extend_from_slice(&h.to_le_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes()); // xhot
        bytes.extend_from_slice(&4u32.to_le_bytes()); // yhot
        bytes.extend_from_slice(&0u32.to_le_bytes()); // delay
        bytes.resize(bytes.len() + (w * h * 4) as usize, 0xff);

        let cur = parse_xcursor_bytes(&bytes, 48, 24).expect("parsed padded xcursor");
        // nominal 48 / logical 24 => buf_scale = 2 (NOT 64/24 = 3!), so hotspot = (4/2, 4/2) = (2.0, 2.0)
        assert!((cur.hotspot.x - 2.0).abs() < 1e-6);
        assert!((cur.hotspot.y - 2.0).abs() < 1e-6);
    }
}
