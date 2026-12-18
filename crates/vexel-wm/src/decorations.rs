use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                surface::WaylandSurfaceRenderElement,
                texture::{TextureBuffer, TextureRenderElement},
                AsRenderElements, Kind,
            },
            gles::{GlesRenderbuffer, GlesRenderer, GlesTexture},
            Bind, ExportMem, Offscreen,
        },
    },
    desktop::{Window, WindowSurfaceType},
    output::Output,
    render_elements,
    utils::{Logical, Point, Rectangle, Scale, Size, Transform},
};
use vexel_protocol::{Appearance, SnapZone, Theme};
use vexel_ui::{render_theme_wallpaper, Canvas, Color, TextAlign, TextStyle};

use crate::state::{
    parse_hex_rgba, AltTabCache, AltTabCacheKey, DecodedWallpaper, TitleBackdrop, TitleBackdropKey,
    TitleCacheKey, TitlebarBtn, TitlebarTextCache, VexelState, WallpaperCacheKey,
};

render_elements! {
    pub VexelRenderElement<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Memory = MemoryRenderBufferRenderElement<GlesRenderer>,
    Texture = TextureRenderElement<GlesTexture>,
    Solid = SolidColorRenderElement,
    Tint = crate::night_light::NightLightTintElement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResizeEdges {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl ResizeEdges {
    pub fn any(self) -> bool {
        self.top || self.bottom || self.left || self.right
    }
}

#[derive(Debug, Clone)]
pub enum HitResult {
    CloseButton(Window),
    MaximizeButton(Window),
    MinimizeButton(Window),
    Titlebar(Window),
    Resize { window: Window, edges: ResizeEdges },
    SnapDivider { output_name: String },
    Client(Window),
}

pub struct TitlebarLayout {
    pub titlebar: Rectangle<i32, Logical>,
    pub outer: Rectangle<i32, Logical>,
    pub close_btn: Rectangle<i32, Logical>,
    pub max_btn: Rectangle<i32, Logical>,
    pub min_btn: Rectangle<i32, Logical>,
    pub accent_badge: Rectangle<i32, Logical>,
}

pub fn compute_titlebar_layout(
    client_loc: Point<i32, Logical>,
    client_size: Size<i32, Logical>,
    theme: &Theme,
) -> TitlebarLayout {
    let tb_h = theme.geometry.titlebar_height.max(26) as i32;
    let w = client_size.w.max(120);
    let h = client_size.h.max(60);

    let titlebar = Rectangle::new((client_loc.x, client_loc.y - tb_h).into(), (w, tb_h).into());
    let outer = Rectangle::new(
        (client_loc.x, client_loc.y - tb_h).into(),
        (w, h + tb_h).into(),
    );

    let btn_h = (tb_h - 8).max(18);
    let btn_w = ((tb_h as f32) * 1.05).round() as i32;
    let btn_y = titlebar.loc.y + (tb_h - btn_h) / 2;
    let gap = 3;
    let right_pad = 5;

    let close_x = titlebar.loc.x + titlebar.size.w - right_pad - btn_w;
    let max_x = close_x - gap - btn_w;
    let min_x = max_x - gap - btn_w;

    let badge_size = (tb_h - 14).clamp(10, 18);
    let badge_x = titlebar.loc.x + 10;
    let badge_y = titlebar.loc.y + (tb_h - badge_size) / 2;

    TitlebarLayout {
        titlebar,
        outer,
        close_btn: Rectangle::new((close_x, btn_y).into(), (btn_w, btn_h).into()),
        max_btn: Rectangle::new((max_x, btn_y).into(), (btn_w, btn_h).into()),
        min_btn: Rectangle::new((min_x, btn_y).into(), (btn_w, btn_h).into()),
        accent_badge: Rectangle::new((badge_x, badge_y).into(), (badge_size, badge_size).into()),
    }
}

pub fn hit_test(state: &VexelState, pos: Point<f64, Logical>) -> Option<HitResult> {
    let px = pos.x.round() as i32;
    let py = pos.y.round() as i32;
    let pt = Point::from((px, py));
    let resize_margin = 6;

    // Check active Snap-Group divider seam (Left+Right 50/50 snapped pair on hovered output)
    if let Some(out) = state.output_at(pos) {
        if let Some((div_x, area_y, area_h, _, _)) = state.snap_group_on_output(&out) {
            if (px - div_x).abs() <= 5 && py >= area_y && py <= area_y + area_h {
                return Some(HitResult::SnapDivider {
                    output_name: out.name(),
                });
            }
        }
    }

    for window in state.space.elements().rev() {
        if !state.window_is_visible(window) {
            continue;
        }
        let Some(loc) = state.space.element_location(window) else {
            continue;
        };
        let geo = window.geometry();
        if geo.size.w <= 0 || geo.size.h <= 0 {
            continue;
        }
        let ssd = state.window_has_ssd(window);
        let render_loc = loc - geo.loc;

        if ssd {
            if window
                .surface_under(pos - render_loc.to_f64(), WindowSurfaceType::POPUP)
                .is_some()
            {
                return Some(HitResult::Client(window.clone()));
            }
            let layout = compute_titlebar_layout(loc, geo.size, &state.theme);
            let is_maximized = state.window_snap(window) == Some(SnapZone::Maximize);
            let margin = if is_maximized { 0 } else { resize_margin };
            let expanded = Rectangle::new(
                (layout.outer.loc.x - margin, layout.outer.loc.y - margin).into(),
                (
                    layout.outer.size.w + margin * 2,
                    layout.outer.size.h + margin * 2,
                )
                    .into(),
            );

            if !expanded.contains(pt) {
                continue;
            }

            // Fitts's Law: on maximized windows extend close button hit box to the top-right corner
            let close_hit = if is_maximized {
                Rectangle::new(
                    (layout.close_btn.loc.x, layout.titlebar.loc.y).into(),
                    (
                        (layout.titlebar.loc.x + layout.titlebar.size.w - layout.close_btn.loc.x)
                            .max(layout.close_btn.size.w),
                        layout.titlebar.size.h,
                    )
                        .into(),
                )
            } else {
                layout.close_btn
            };

            if close_hit.contains(pt) {
                return Some(HitResult::CloseButton(window.clone()));
            }
            if layout.max_btn.contains(pt) {
                return Some(HitResult::MaximizeButton(window.clone()));
            }
            if layout.min_btn.contains(pt) {
                return Some(HitResult::MinimizeButton(window.clone()));
            }

            if !is_maximized {
                let left = px <= layout.outer.loc.x + resize_margin;
                let right = px >= layout.outer.loc.x + layout.outer.size.w - resize_margin;
                let top = py <= layout.outer.loc.y + resize_margin;
                let bottom = py >= layout.outer.loc.y + layout.outer.size.h - resize_margin;
                let edges = ResizeEdges {
                    top,
                    bottom,
                    left,
                    right,
                };
                if edges.any() {
                    return Some(HitResult::Resize {
                        window: window.clone(),
                        edges,
                    });
                }
            }

            if layout.titlebar.contains(pt) {
                return Some(HitResult::Titlebar(window.clone()));
            }

            let client_rect = Rectangle::new(loc, geo.size);
            if client_rect.contains(pt) {
                return Some(HitResult::Client(window.clone()));
            }
        } else {
            // CSD windows (GTK3/GTK4/Firefox/Chromium) may have outer resize margins inside their
            // wl_surface input region and popups outside `geo` — test the surface tree at
            // `render_loc = loc - geo.loc` first so resize borders & popups route to the client.
            if window
                .surface_under(pos - render_loc.to_f64(), WindowSurfaceType::ALL)
                .is_some()
            {
                return Some(HitResult::Client(window.clone()));
            }
            let client_rect = Rectangle::new(loc, geo.size);
            if client_rect.contains(pt) {
                return Some(HitResult::Client(window.clone()));
            }
        }
    }

    None
}

fn push_solid_cached(
    out: &mut Vec<VexelRenderElement>,
    buf: &mut SolidColorBuffer,
    rect: Rectangle<i32, Logical>,
    rgba: [f32; 4],
    scale: Scale<f64>,
) {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return;
    }
    buf.update(rect.size, rgba);
    let elem = SolidColorRenderElement::from_buffer(
        buf,
        rect.loc.to_physical_precise_round(scale),
        scale,
        rgba[3],
        Kind::Unspecified,
    );
    out.push(VexelRenderElement::Solid(elem));
}

fn color_or(hex: &str, fallback: [f32; 4]) -> [f32; 4] {
    parse_hex_rgba(hex).unwrap_or(fallback)
}

fn with_alpha(mut c: [f32; 4], alpha: f32) -> [f32; 4] {
    c[3] = alpha;
    c
}

/// Loads a custom PNG/JPG/WebP/BMP wallpaper image scaled to cover `(w, h)` cleanly.
fn load_custom_wallpaper_canvas(path: &str, w: u32, h: u32) -> Option<Canvas> {
    let img = image::open(path).ok()?;
    let resized = img
        .resize_to_fill(w, h, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let mut canvas = Canvas::new(w, h)?;
    let dst = canvas.as_rgba_bytes_mut();
    let src = resized.as_raw();
    let len = dst.len().min(src.len()) & !3;
    for (s, d) in src[..len]
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst[..len].as_chunks_mut::<4>().0.iter_mut())
    {
        // Opaque wallpaper bytes (premultiplied == straight when alpha = 255)
        d[0] = s[0];
        d[1] = s[1];
        d[2] = s[2];
        d[3] = 255;
    }
    Some(canvas)
}

/// Starts (once per key) decoding a custom wallpaper on a worker thread; the result is
/// delivered to `state.wallpaper_decoded` through the event loop, which then redraws.
fn request_wallpaper_decode(state: &mut VexelState, key: WallpaperCacheKey, need_blur: bool) {
    if !state.wallpaper_decode_pending.insert(key.clone()) {
        return;
    }
    let blur_radius = state.theme.effects.blur_radius;
    let (tx, rx) = smithay::reexports::calloop::channel::channel::<(
        WallpaperCacheKey,
        Option<DecodedWallpaper>,
    )>();
    let inserted = state.loop_handle.insert_source(rx, |evt, _, state| {
        if let smithay::reexports::calloop::channel::Event::Msg((key, decoded)) = evt {
            state.wallpaper_decode_pending.remove(&key);
            // Bound orphaned results (theme/scale changed while decoding).
            if state.wallpaper_decoded.len() > 4 {
                state.wallpaper_decoded.clear();
            }
            state.wallpaper_decoded.insert(key, decoded);
            state.mark_dirty();
        }
    });
    if let Err(err) = inserted {
        tracing::warn!(error = %err, "failed to register wallpaper decode channel");
        state.wallpaper_decode_pending.remove(&key);
        state.wallpaper_decoded.insert(key, None);
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("vexel-wallpaper".into())
        .spawn(move || {
            let decoded = load_custom_wallpaper_canvas(
                &key.wallpaper_path,
                key.width.max(1) as u32,
                key.height.max(1) as u32,
            )
            .map(|canvas| {
                let blurred = if need_blur {
                    canvas.blur_downsampled(blur_radius)
                } else {
                    None
                };
                DecodedWallpaper { canvas, blurred }
            });
            let _ = tx.send((key, decoded));
        });
    if spawned.is_err() {
        tracing::warn!("failed to spawn wallpaper decode thread");
    }
}

fn wallpaper_px_scale(scale: Scale<f64>) -> f64 {
    scale.x.clamp(0.5, 4.0)
}

/// Physical pixel size of the cached wallpaper (and its blurred variant) for an output.
fn wallpaper_px_size(logical: Size<i32, Logical>, scale: Scale<f64>) -> (i32, i32) {
    let px = wallpaper_px_scale(scale);
    (
        ((logical.w.max(1) as f64 * px).ceil() as i32).min(7680),
        ((logical.h.max(1) as f64 * px).ceil() as i32).min(4320),
    )
}

/// Renders (and caches) either the configured custom image wallpaper or the procedural theme wallpaper
/// at crisp HiDPI physical resolution (scaled up to 2x for sharp 4K/Retina displays).
pub fn push_wallpaper(
    out: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    loc: Point<i32, Logical>,
    logical_size: Size<i32, Logical>,
    scale: Scale<f64>,
) {
    // Render at the exact physical output resolution (not a blanket 2x for any scale > 1),
    // so e.g. 1.25x outputs don't allocate a ~2.5x oversized wallpaper texture.
    let px_scale = wallpaper_px_scale(scale);
    let (w, h) = wallpaper_px_size(logical_size, scale);
    let wp_path_str = state.config.wallpaper.as_deref().unwrap_or("");
    let theme_id_str = state.theme.meta.id.as_str();
    let need_blur = state.theme.effects.blur_radius > 0;

    // Allocation-free fast path on cache hit (wallpaper_cache holds <= 6 entries)
    let has_wp = state.wallpaper_cache.keys().any(|k| {
        k.width == w
            && k.height == h
            && k.theme_id == theme_id_str
            && k.wallpaper_path == wp_path_str
    });
    let has_blur = !need_blur
        || state.blurred_wallpaper_cache.keys().any(|k| {
            k.width == w
                && k.height == h
                && k.theme_id == theme_id_str
                && k.wallpaper_path == wp_path_str
        });

    if !has_wp || !has_blur {
        let wp_path = wp_path_str.to_string();
        let key = WallpaperCacheKey {
            width: w,
            height: h,
            theme_id: theme_id_str.to_string(),
            wallpaper_path: wp_path.clone(),
        };
        if !has_wp {
            // Keep cache bounded (e.g. after theme switches or window resizes)
            if state.wallpaper_cache.len() > 6 {
                state.wallpaper_cache.clear();
            }
            let fb_bg = Color::from_hex_or(&state.theme.colors.bg, Color::rgba(14, 17, 23, 255));
            let fb_acc =
                Color::from_hex_or(&state.theme.colors.accent, Color::rgba(76, 139, 245, 255));
            // Custom images are decoded/scaled/blurred on a worker thread (a 24 MP JPEG takes
            // hundreds of ms and ~100 MB of temporary RGBA); until then only the clear color
            // shows instead of stalling every output's frame.
            let mut precomputed_blur: Option<Canvas> = None;
            let custom_canvas = if !wp_path.is_empty() {
                match state.wallpaper_decoded.remove(&key) {
                    Some(Some(decoded)) => {
                        precomputed_blur = decoded.blurred;
                        Some(decoded.canvas)
                    }
                    Some(None) => None,
                    None => {
                        request_wallpaper_decode(state, key, need_blur);
                        return;
                    }
                }
            } else {
                None
            };
            let canvas = custom_canvas.or_else(|| {
                render_theme_wallpaper(
                    w as u32,
                    h as u32,
                    &state.theme.meta.id,
                    fb_bg,
                    fb_acc,
                    px_scale as f32,
                )
            });
            if let Some(canvas) = canvas {
                if need_blur {
                    if state.blurred_wallpaper_cache.len() > 6 {
                        state.blurred_wallpaper_cache.clear();
                    }
                    let blurred = precomputed_blur
                        .take()
                        .or_else(|| canvas.blur_downsampled(state.theme.effects.blur_radius));
                    if let Some(blurred) = blurred {
                        state.blurred_wallpaper_cache.insert(key.clone(), blurred);
                    }
                }
                // Upload once to the GPU and drop the CPU pixels (a 4K wallpaper would
                // otherwise keep ~33 MB of RGBA resident in the compositor).
                match TextureBuffer::from_memory(
                    renderer,
                    canvas.as_rgba_bytes(),
                    Fourcc::Xbgr8888,
                    (w, h),
                    false,
                    1,
                    Transform::Normal,
                    Some(vec![Rectangle::from_size((w, h).into())]),
                ) {
                    Ok(tex) => {
                        state.wallpaper_cache.insert(key, tex);
                    }
                    Err(err) => tracing::warn!(error = ?err, "failed to upload wallpaper texture"),
                }
            }
        } else if !has_blur && !wp_path.is_empty() {
            // Theme switched to Frosted Fluent while a custom wallpaper was cached: re-decode
            // it asynchronously (the worker also produces the blurred variant).
            state.wallpaper_cache.remove(&key);
            request_wallpaper_decode(state, key, true);
            return;
        } else if !has_blur {
            // Theme switched to Frosted Fluent while wallpaper_cache already had an entry
            let fb_bg = Color::from_hex_or(&state.theme.colors.bg, Color::rgba(14, 17, 23, 255));
            let fb_acc =
                Color::from_hex_or(&state.theme.colors.accent, Color::rgba(76, 139, 245, 255));
            let custom_canvas = if !wp_path.is_empty() {
                load_custom_wallpaper_canvas(&wp_path, w as u32, h as u32)
            } else {
                None
            };
            if let Some(canvas) = custom_canvas.or_else(|| {
                render_theme_wallpaper(
                    w as u32,
                    h as u32,
                    &state.theme.meta.id,
                    fb_bg,
                    fb_acc,
                    px_scale as f32,
                )
            }) {
                if let Some(blurred) = canvas.blur_downsampled(state.theme.effects.blur_radius) {
                    state.blurred_wallpaper_cache.insert(key, blurred);
                }
            }
        }
    }

    if let Some((_, buf)) = state.wallpaper_cache.iter().find(|(k, _)| {
        k.width == w
            && k.height == h
            && k.theme_id == theme_id_str
            && k.wallpaper_path == wp_path_str
    }) {
        out.push(VexelRenderElement::Texture(
            TextureRenderElement::from_texture_buffer(
                loc.to_f64().to_physical(scale),
                buf,
                None,
                None,
                Some(logical_size),
                Kind::Unspecified,
            ),
        ));
    }
}

/// Scales an icon of `w`×`h` to fit a `box_px` square, keeping its aspect ratio.
fn fit_icon(w: u32, h: u32, box_px: u32) -> (i32, i32) {
    let longest = w.max(h).max(1) as f32;
    let k = box_px as f32 / longest;
    (
        ((w as f32 * k).round() as i32).max(1),
        ((h as f32 * k).round() as i32).max(1),
    )
}

fn app_badge_label(app_id: &str, title: &str) -> String {
    let id = app_id.to_ascii_lowercase();
    if id.contains("term")
        || id.contains("foot")
        || id.contains("alacritty")
        || id.contains("kitty")
    {
        return ">_".to_string();
    }
    if id.contains("files") || id.contains("nautilus") || id.contains("thunar") {
        return "FS".to_string();
    }
    if id.contains("view") || id.contains("imv") || id.contains("loupe") {
        return "IM".to_string();
    }
    if id.contains("taskmgr") || id.contains("htop") || id.contains("btop") {
        return "TM".to_string();
    }
    if id.contains("settings") {
        return "ST".to_string();
    }
    if id.contains("disk") {
        return "DK".to_string();
    }
    if id.contains("store") {
        return "PK".to_string();
    }
    if id.contains("shot") {
        return "SS".to_string();
    }
    if id.contains("edit") || id.contains("vim") || id.contains("nvim") {
        return "ED".to_string();
    }
    if id.contains("clip") {
        return "CB".to_string();
    }
    if id.contains("firefox") || id.contains("chrom") || id.contains("brave") || id.contains("zen")
    {
        return "WB".to_string();
    }
    let src = if !app_id.is_empty() { app_id } else { title };
    let chars: String = src
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase();
    if chars.is_empty() {
        "VX".to_string()
    } else {
        chars
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TitlebarChromeGeometry {
    rounded: bool,
    border_pad: i32,
    canvas_rect: Rectangle<i32, Logical>,
    side_y: i32,
    side_h: i32,
}

fn compute_titlebar_chrome_geometry(
    layout: &TitlebarLayout,
    snapped: bool,
    window_radius: u32,
    bw: i32,
) -> TitlebarChromeGeometry {
    let rounded = !snapped && window_radius > 1;
    // When rounded, extend the titlebar canvas outward by `bw` on left/top/right so its rounded
    // stroke aligns pixel-for-pixel with the outer solid borders below the titlebar.
    let border_pad = if rounded { bw } else { 0 };
    let tb_w = layout.titlebar.size.w.max(24);
    let tb_h = layout.titlebar.size.h.max(20);
    let canvas_rect = Rectangle::new(
        (
            layout.titlebar.loc.x - border_pad,
            layout.titlebar.loc.y - border_pad,
        )
            .into(),
        (tb_w + border_pad * 2, tb_h + border_pad).into(),
    );
    let side_y = if rounded {
        layout.outer.loc.y + layout.titlebar.size.h
    } else {
        layout.outer.loc.y
    };
    let side_h = if rounded {
        (layout.outer.size.h - layout.titlebar.size.h).max(1)
    } else {
        layout.outer.size.h
    };
    TitlebarChromeGeometry {
        rounded,
        border_pad,
        canvas_rect,
        side_y,
        side_h,
    }
}

/// Push SSD titlebar (full 2x HiDPI cached Mockup chrome!), focus border, and soft drop shadow
/// in **front-to-back** order.
#[allow(clippy::too_many_arguments)]
pub fn push_window_chrome(
    out: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    window: &Window,
    local_client_loc: Point<i32, Logical>,
    local_pointer: Point<f64, Logical>,
    is_focused: bool,
    scale: Scale<f64>,
) {
    let geo = window.geometry();
    if geo.size.w <= 0 || geo.size.h <= 0 {
        return;
    }

    let is_fluent = state.theme.effects.blur_radius > 0;
    let is_light = state.theme.meta.appearance == Appearance::Light;
    let snapped = state.window_is_snapped(window);

    let bw = state.theme.geometry.border_width.max(1) as i32;
    let border_col = if is_focused {
        let c = color_or(&state.theme.colors.border_active, [0.3, 0.55, 0.96, 1.0]);
        if is_fluent {
            with_alpha(c, 0.72)
        } else {
            c
        }
    } else if is_fluent {
        [0.62, 0.72, 0.93, 0.20]
    } else {
        color_or(&state.theme.colors.border, [0.16, 0.18, 0.23, 1.0])
    };

    let shadow_strength = state.theme.effects.shadow_strength;
    let win_key = VexelState::window_key(window);

    if !state.window_has_ssd(window) {
        // CSD windows (GTK4/libadwaita, Chromium, Firefox) render their own rounded corners,
        // focus highlights, and drop shadows — do NOT paint a sharp 90° WM border over rounded corners.
        return;
    }

    let layout = compute_titlebar_layout(local_client_loc, geo.size, &state.theme);
    let _ = local_pointer;
    let is_maximized = state.window_snap(window) == Some(SnapZone::Maximize);
    let top_radius = if snapped {
        0
    } else {
        state.theme.geometry.window_radius as i32
    };
    let chrome_geo =
        compute_titlebar_chrome_geometry(&layout, snapped, state.theme.geometry.window_radius, bw);
    let rounded = chrome_geo.rounded;
    let border_pad = chrome_geo.border_pad;

    let hover_btn: u8 = match (&win_key, &state.hovered_titlebar_btn) {
        (Some(wk), Some((hk, TitlebarBtn::Close))) if wk == hk => 3,
        (Some(wk), Some((hk, TitlebarBtn::Maximize))) if wk == hk => 2,
        (Some(wk), Some((hk, TitlebarBtn::Minimize))) if wk == hk => 1,
        _ => 0,
    };

    // 1. Full cached 2x HiDPI Mockup titlebar (rounded top corners, Fluent glass, app badge, title, buttons!)
    if let Some(ref win_key) = win_key {
        // Rasterize at the output's (ceil'd) scale instead of a fixed 2x: on 1.0x outputs
        // this cuts titlebar pixels (CPU raster + GPU texture) by 4x.
        let tb_scale: i32 = (scale.x.ceil() as i32).clamp(1, 3);
        let tb_w = layout.titlebar.size.w.max(24);
        let tb_h = layout.titlebar.size.h.max(20);
        let canvas_loc = chrome_geo.canvas_rect.loc;
        let canvas_w = chrome_geo.canvas_rect.size.w;
        let canvas_h = chrome_geo.canvas_rect.size.h;
        let buf_w = (canvas_w * tb_scale) as u32;
        let buf_h = (canvas_h * tb_scale) as u32;

        let pressed_btn: u8 = match state.pressed_titlebar_btn.as_ref() {
            Some((pk, TitlebarBtn::Minimize)) if pk == win_key && hover_btn == 1 => 1,
            Some((pk, TitlebarBtn::Maximize)) if pk == win_key && hover_btn == 2 => 2,
            Some((pk, TitlebarBtn::Close)) if pk == win_key && hover_btn == 3 => 3,
            _ => 0,
        };

        let scale_milli = (tb_scale as u32) * 1000;
        let out_logical =
            state.output_geometry_or_default(state.output_for_window(window).as_ref());
        let (target_wp_w, target_wp_h) = wallpaper_px_size(out_logical.size, scale);
        // Frosted Fluent backdrop (blurred wallpaper under a tint): best match for this output.
        let blurred_key = if is_fluent {
            state
                .blurred_wallpaper_cache
                .keys()
                .find(|k| {
                    k.theme_id == state.theme.meta.id
                        && k.width == target_wp_w
                        && k.height == target_wp_h
                })
                .or_else(|| {
                    state
                        .blurred_wallpaper_cache
                        .keys()
                        .find(|k| k.theme_id == state.theme.meta.id)
                })
                .cloned()
        } else {
            None
        };
        let frosted = blurred_key.is_some();

        // Zero-allocation cache hit check against borrowed window title/app_id strings
        let needs_rebuild = match state.title_cache.get(win_key) {
            Some(c)
                if c.key.width == canvas_w
                    && c.key.height == canvas_h
                    && c.key.focused == is_focused
                    && c.key.snapped == snapped
                    && c.key.maximized == is_maximized
                    && c.key.hover_btn == hover_btn
                    && c.key.pressed_btn == pressed_btn
                    && c.key.scale_milli == scale_milli
                    && c.key.frosted == frosted
                    && c.key.theme_id == state.theme.meta.id =>
            {
                window
                    .toplevel()
                    .map(|t| {
                        smithay::wayland::compositor::with_states(t.wl_surface(), |states| {
                            let guard = states
                                .data_map
                                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                                .map(|d| d.lock().unwrap());
                            let raw_title = guard
                                .as_ref()
                                .and_then(|d| d.title.as_deref())
                                .unwrap_or("");
                            let app_id = guard
                                .as_ref()
                                .and_then(|d| d.app_id.as_deref())
                                .unwrap_or("");
                            let display_title = if !raw_title.is_empty() {
                                raw_title
                            } else if !app_id.is_empty() {
                                app_id
                            } else {
                                "VEXEL Window"
                            };
                            c.key.title != display_title || c.key.app_id != app_id
                        })
                    })
                    .unwrap_or(true)
            }
            _ => true,
        };

        if needs_rebuild {
            let (raw_title, app_id) = VexelState::window_title_and_app_id(window);
            let display_title = if !raw_title.is_empty() {
                raw_title
            } else if !app_id.is_empty() {
                app_id.clone()
            } else {
                "VEXEL Window".to_string()
            };
            let cache_key = TitleCacheKey {
                title: display_title.clone(),
                app_id: app_id.clone(),
                width: canvas_w,
                height: canvas_h,
                focused: is_focused,
                snapped,
                maximized: is_maximized,
                hover_btn,
                pressed_btn,
                theme_id: state.theme.meta.id.clone(),
                scale_milli,
                frosted,
            };
            if let Some(mut canvas) = Canvas::new(buf_w, buf_h) {
                let s = tb_scale as f32;
                let w = buf_w as f32;
                let h = buf_h as f32;
                let pad_x = (border_pad * tb_scale) as f32;
                let pad_y = (border_pad * tb_scale) as f32;
                let inner_w = (tb_w * tb_scale) as f32;
                let inner_h = (tb_h * tb_scale) as f32;
                canvas.clear(Color::TRANSPARENT);

                let tb_hex = if is_focused {
                    &state.theme.colors.titlebar
                } else {
                    &state.theme.colors.titlebar_inactive
                };
                let mut tb_bg = Color::from_hex_or(tb_hex, Color::rgba(24, 27, 36, 255));
                if is_fluent {
                    tb_bg = tb_bg.with_alpha(if is_focused { 214 } else { 184 });
                }

                let accent =
                    Color::from_hex_or(&state.theme.colors.accent, Color::rgba(76, 139, 245, 255));
                let err_col =
                    Color::from_hex_or(&state.theme.colors.err, Color::rgba(229, 91, 105, 255));
                let divider = if is_fluent {
                    Color::rgba(158, 184, 236, 46)
                } else {
                    Color::from_hex_or(&state.theme.colors.border, Color::rgba(40, 45, 59, 255))
                };
                let fg_pri = Color::from_hex_or(&state.theme.colors.text_primary, Color::WHITE);
                let fg_sec = Color::from_hex_or(
                    &state.theme.colors.text_secondary,
                    Color::rgba(154, 163, 181, 255),
                );
                let icon_col = if is_focused { fg_pri } else { fg_sec };
                let hover_bg = if is_light {
                    Color::rgba(15, 23, 42, 22)
                } else if is_fluent {
                    Color::rgba(160, 186, 240, 32)
                } else {
                    Color::rgba(255, 255, 255, 24)
                };

                // Rounded top-corners titlebar fill (with real Frosted Fluent blurred wallpaper backdrop!)
                let radius = if rounded {
                    (top_radius as f32 * s).min(h * 0.48)
                } else {
                    0.0
                };
                let bw_px = (bw as f32 * s).max(1.5);
                let b_col = Color::rgba(
                    (border_col[0] * 255.0).round() as u8,
                    (border_col[1] * 255.0).round() as u8,
                    (border_col[2] * 255.0).round() as u8,
                    (border_col[3] * 255.0).round() as u8,
                );
                if frosted {
                    // Backdrop is drawn as its own texture below (position-dependent).
                } else if rounded {
                    // Inset opaque-border fills to the stroke centerline so anti-aliased outer
                    // corners stay crisp without a dark background fringe.
                    let fill_inset = if b_col.a == 255 { bw_px * 0.5 } else { 0.0 };
                    canvas.fill_rounded_rect(
                        fill_inset,
                        fill_inset,
                        (w - fill_inset * 2.0).max(1.0),
                        h + radius - fill_inset,
                        (radius - fill_inset).max(0.0),
                        tb_bg,
                    );
                } else {
                    canvas.fill_rect_fast(0, 0, buf_w as i32, buf_h as i32, tb_bg);
                }

                // Subtle Frosted Fluent glass specular highlight along top inner edge
                if is_fluent {
                    let hl_inset = (radius * 0.6).max(pad_x);
                    canvas.fill_rect_fast(
                        hl_inset as i32,
                        pad_y as i32,
                        (w - hl_inset * 2.0).max(1.0) as i32,
                        s as i32,
                        Color::rgba(255, 255, 255, if is_focused { 26 } else { 14 }),
                    );
                }

                // Crisp bottom divider line strictly inside the left/right borders
                canvas.fill_rect_fast(
                    pad_x as i32,
                    (h - s.max(1.0)) as i32,
                    inner_w as i32,
                    s.max(1.0) as i32,
                    divider,
                );

                // Crisp top/side rounded border stroke aligned with outer solid borders below
                if rounded {
                    canvas.stroke_rounded_rect(0.0, 0.0, w, h + radius, radius, bw_px, b_col);
                }

                // Left Mockup App Badge (`.win-app-badge`: accent_soft pill + monospace icon!)
                let badge_x =
                    pad_x + (layout.accent_badge.loc.x - layout.titlebar.loc.x) as f32 * s;
                let badge_h = (tb_h as f32 * 0.62).clamp(16.0, 22.0) * s;
                let badge_w = badge_h * 1.18;
                let badge_y = pad_y + (inner_h - badge_h) * 0.5;
                // Themed app icon (same icon the taskbar shows); the monospace badge pill
                // is only the fallback for apps the icon theme knows nothing about.
                let icon_px = badge_h.round() as u32;
                let slot_w = if let Some(icon) = state.app_icon(&app_id, icon_px) {
                    let (dw, dh) = fit_icon(icon.width, icon.height, icon_px);
                    let ix = (badge_x + (badge_h - dw as f32) * 0.5).round() as i32;
                    let iy = (badge_y + (badge_h - dh as f32) * 0.5).round() as i32;
                    let mut rgba = icon.rgba;
                    if !is_focused {
                        // Unfocused windows: fade the icon like the title text.
                        for px in rgba.as_chunks_mut::<4>().0 {
                            px[3] = (px[3] as u16 * 170 / 255) as u8;
                        }
                    }
                    canvas.draw_rgba_scaled_smooth(&rgba, icon.width, icon.height, ix, iy, dw, dh);
                    badge_h
                } else {
                    let badge_bg = if is_focused {
                        accent.with_alpha(if is_light { 34 } else { 46 })
                    } else {
                        accent.with_alpha(20)
                    };
                    canvas.fill_rounded_rect(badge_x, badge_y, badge_w, badge_h, 4.0 * s, badge_bg);
                    let badge_lbl = app_badge_label(&app_id, &display_title);
                    let mono_family = state.theme.typography.mono_font.clone();
                    state.text_engine.draw_text(
                        &mut canvas,
                        &badge_lbl,
                        badge_x as i32,
                        badge_y as i32,
                        badge_w as i32,
                        badge_h as i32,
                        TextStyle {
                            font_family: Some(&mono_family),
                            monospace: true,
                            size: (badge_h * 0.52).clamp(13.0, 24.0),
                            bold: true,
                            color: if is_focused { accent } else { fg_sec },
                            align: TextAlign::Center,
                        },
                    );
                    badge_w
                };

                // Window title text
                let title_x = (badge_x + slot_w + 8.0 * s).round() as i32;
                let min_rel_x = (pad_x + (layout.min_btn.loc.x - layout.titlebar.loc.x) as f32 * s)
                    .round() as i32;
                let title_w = (min_rel_x - 8 * tb_scale - title_x).max(0);
                if title_w > 16 {
                    let ui_family = state.theme.typography.ui_font.clone();
                    let font_size = (state.theme.typography.base_size * 0.94 * s).clamp(16.0, 40.0);
                    state.text_engine.draw_text_ellipsized(
                        &mut canvas,
                        &display_title,
                        title_x,
                        pad_y as i32,
                        title_w,
                        inner_h as i32,
                        TextStyle {
                            font_family: Some(&ui_family),
                            monospace: false,
                            size: font_size,
                            bold: is_focused,
                            color: if is_focused { fg_pri } else { fg_sec },
                            align: TextAlign::Left,
                        },
                    );
                }

                // Window control buttons (Minimize / Maximize / Close) with rounded hover pills
                let draw_btn = |canvas: &mut Canvas, rect: Rectangle<i32, Logical>, kind: u8| {
                    let bx = pad_x + (rect.loc.x - layout.titlebar.loc.x) as f32 * s;
                    let by = pad_y + (rect.loc.y - layout.titlebar.loc.y) as f32 * s;
                    let bw_f = rect.size.w as f32 * s;
                    let bh_f = rect.size.h as f32 * s;
                    let is_hov = hover_btn == kind;
                    let is_pressed = pressed_btn == kind;
                    if is_pressed {
                        let bg = if kind == 3 {
                            Color::rgba(
                                (err_col.r as f32 * 0.78) as u8,
                                (err_col.g as f32 * 0.78) as u8,
                                (err_col.b as f32 * 0.78) as u8,
                                255,
                            )
                        } else {
                            accent.with_alpha(72)
                        };
                        canvas.fill_rounded_rect(bx, by, bw_f, bh_f, 4.0 * s, bg);
                    } else if is_hov {
                        let bg = if kind == 3 { err_col } else { hover_bg };
                        canvas.fill_rounded_rect(bx, by, bw_f, bh_f, 4.0 * s, bg);
                    }
                    let fg = if kind == 3 && is_hov {
                        Color::WHITE
                    } else {
                        icon_col
                    };
                    let cx = (bx + bw_f * 0.5).round() as i32;
                    let cy = (by + bh_f * 0.5).round() as i32;
                    let t = (1.5 * s).round().max(2.0) as i32;
                    match kind {
                        1 => {
                            // Minimize line
                            let lw = (10.0 * s).round() as i32;
                            canvas.fill_rect_fast(cx - lw / 2, cy + (2.0 * s) as i32, lw, t, fg);
                        }
                        2 => {
                            if is_maximized {
                                // Restore crisp double-square icon
                                let sz = (8.0 * s).round() as i32;
                                let off = (2.5 * s).round().max(2.0) as i32;
                                // Back (upper-right) square partial L-frame
                                let bx0 = cx - sz / 2 + off / 2;
                                let by0 = cy - sz / 2 - off / 2;
                                canvas.fill_rect_fast(bx0, by0, sz, t, fg);
                                canvas.fill_rect_fast(bx0 + sz - t, by0, t, sz, fg);
                                // Front (lower-left) hollow square
                                let fx0 = cx - sz / 2 - off / 2;
                                let fy0 = cy - sz / 2 + off / 2;
                                canvas.fill_rect_fast(fx0, fy0, sz, t, fg);
                                canvas.fill_rect_fast(fx0, fy0 + sz - t, sz, t, fg);
                                canvas.fill_rect_fast(fx0, fy0, t, sz, fg);
                                canvas.fill_rect_fast(fx0 + sz - t, fy0, t, sz, fg);
                            } else {
                                // Maximize crisp hollow square
                                let sz = (9.5 * s).round() as i32;
                                let x0 = cx - sz / 2;
                                let y0 = cy - sz / 2;
                                canvas.fill_rect_fast(x0, y0, sz, t, fg);
                                canvas.fill_rect_fast(x0, y0 + sz - t, sz, t, fg);
                                canvas.fill_rect_fast(x0, y0, t, sz, fg);
                                canvas.fill_rect_fast(x0 + sz - t, y0, t, sz, fg);
                            }
                        }
                        3 => {
                            // Close crisp anti-aliased X
                            let half = 4.6 * s;
                            let cx_f = bx + bw_f * 0.5;
                            let cy_f = by + bh_f * 0.5;
                            let stroke_w = (1.6 * s).max(2.0);
                            canvas.draw_line_aa(
                                cx_f - half,
                                cy_f - half,
                                cx_f + half,
                                cy_f + half,
                                stroke_w,
                                fg,
                            );
                            canvas.draw_line_aa(
                                cx_f - half,
                                cy_f + half,
                                cx_f + half,
                                cy_f - half,
                                stroke_w,
                                fg,
                            );
                        }
                        _ => {}
                    }
                };
                draw_btn(&mut canvas, layout.min_btn, 1);
                draw_btn(&mut canvas, layout.max_btn, 2);
                draw_btn(&mut canvas, layout.close_btn, 3);

                // GPU upload only; the CPU canvas is dropped right after.
                match TextureBuffer::from_memory(
                    renderer,
                    canvas.as_rgba_bytes(),
                    Fourcc::Abgr8888,
                    (buf_w as i32, buf_h as i32),
                    false,
                    tb_scale,
                    Transform::Normal,
                    None,
                ) {
                    Ok(tex) => {
                        let backdrop = state.title_cache.remove(win_key).and_then(|c| c.backdrop);
                        state.title_cache.insert(
                            win_key.clone(),
                            TitlebarTextCache {
                                key: cache_key,
                                buffer: tex,
                                backdrop,
                            },
                        );
                    }
                    Err(err) => tracing::warn!(error = ?err, "failed to upload titlebar texture"),
                }
            }
        }

        // Frosted backdrop layer: re-sampled when the window moves (32 px steps) without
        // touching the title/icon/button layer above it.
        if let Some(wp_key) = blurred_key {
            let bd_key = TitleBackdropKey {
                width: canvas_w,
                height: canvas_h,
                focused: is_focused,
                rounded,
                scale_milli,
                pos_q: (canvas_loc.x / 32, canvas_loc.y / 32),
                wallpaper: wp_key,
            };
            let stale = state
                .title_cache
                .get(win_key)
                .is_some_and(|c| c.backdrop.as_ref().is_none_or(|b| b.key != bd_key));
            if stale {
                let built = state
                    .blurred_wallpaper_cache
                    .get(&bd_key.wallpaper)
                    .and_then(|blurred_wp| {
                        let mut canvas = Canvas::new(buf_w, buf_h)?;
                        canvas.clear(Color::TRANSPARENT);
                        let s = tb_scale as f32;
                        let h = buf_h as f32;
                        let tb_hex = if is_focused {
                            &state.theme.colors.titlebar
                        } else {
                            &state.theme.colors.titlebar_inactive
                        };
                        let tb_bg = Color::from_hex_or(tb_hex, Color::rgba(24, 27, 36, 255))
                            .with_alpha(if is_focused { 214 } else { 184 });
                        let radius = if rounded {
                            (top_radius as f32 * s).min(h * 0.48)
                        } else {
                            0.0
                        };
                        let ow = out_logical.size.w.max(1) as f32;
                        let oh = out_logical.size.h.max(1) as f32;
                        let local_x = (canvas_loc.x - out_logical.loc.x) as f32;
                        let local_y = (canvas_loc.y - out_logical.loc.y) as f32;
                        let u0 = (local_x / ow).clamp(0.0, 1.0);
                        let v0 = (local_y / oh).clamp(0.0, 1.0);
                        let u1 = ((local_x + canvas_w as f32) / ow).clamp(0.0, 1.0);
                        let v1 = ((local_y + canvas_h as f32) / oh).clamp(0.0, 1.0);
                        canvas.fill_frosted_backdrop(
                            blurred_wp, u0, v0, u1, v1, tb_bg, radius, false,
                        );
                        TextureBuffer::from_memory(
                            renderer,
                            canvas.as_rgba_bytes(),
                            Fourcc::Abgr8888,
                            (buf_w as i32, buf_h as i32),
                            false,
                            tb_scale,
                            Transform::Normal,
                            None,
                        )
                        .map_err(|err| {
                            tracing::warn!(error = ?err, "failed to upload titlebar backdrop")
                        })
                        .ok()
                    });
                if let Some(cached) = state.title_cache.get_mut(win_key) {
                    cached.backdrop = built.map(|buffer| TitleBackdrop {
                        key: bd_key,
                        buffer,
                    });
                }
            }
        } else if let Some(cached) = state.title_cache.get_mut(win_key) {
            cached.backdrop = None;
        }

        if let Some(cached) = state.title_cache.get(win_key) {
            let loc = canvas_loc
                .to_physical_precise_round::<_, i32>(scale)
                .to_f64();
            // Front-to-back: title/icon/buttons first, frosted backdrop underneath.
            for buffer in
                std::iter::once(&cached.buffer).chain(cached.backdrop.as_ref().map(|b| &b.buffer))
            {
                out.push(VexelRenderElement::Texture(
                    TextureRenderElement::from_texture_buffer(
                        loc,
                        buffer,
                        None,
                        None,
                        None,
                        Kind::Unspecified,
                    ),
                ));
            }
        }
    }

    // 2. Crisp outer 1px border + 3. Soft multi-layer drop shadow (cached persistent SolidColorBuffers!)
    if let Some(key) = win_key {
        let chrome = state.chrome_cache.entry(key).or_default();
        if rounded {
            // Titlebar canvas already draws the rounded top arch and titlebar-height side borders
            // at `[outer.x - bw, outer.x + outer.w + bw]`. Continue left/right solid borders below
            // the titlebar so there is never an overlapping double vertical border.
            let side_y = chrome_geo.side_y;
            let side_h = chrome_geo.side_h;
            push_solid_cached(
                out,
                &mut chrome.borders[1],
                Rectangle::new(
                    (
                        layout.outer.loc.x - bw,
                        layout.outer.loc.y + layout.outer.size.h,
                    )
                        .into(),
                    (layout.outer.size.w + bw * 2, bw).into(),
                ),
                border_col,
                scale,
            );
            push_solid_cached(
                out,
                &mut chrome.borders[2],
                Rectangle::new(
                    (layout.outer.loc.x - bw, side_y).into(),
                    (bw, side_h).into(),
                ),
                border_col,
                scale,
            );
            push_solid_cached(
                out,
                &mut chrome.borders[3],
                Rectangle::new(
                    (layout.outer.loc.x + layout.outer.size.w, side_y).into(),
                    (bw, side_h).into(),
                ),
                border_col,
                scale,
            );
        } else {
            push_border_frame(
                out,
                &mut chrome.borders,
                layout.outer,
                bw,
                border_col,
                scale,
            );
        }
        if !snapped {
            let shadow_outer = if top_radius > 2 {
                // Slightly recess shadow top below rounded corner arc so no square shadow ears peek above
                let r_off = (top_radius / 2).min(5);
                Rectangle::new(
                    (layout.outer.loc.x, layout.outer.loc.y + r_off).into(),
                    (layout.outer.size.w, (layout.outer.size.h - r_off).max(1)).into(),
                )
            } else {
                layout.outer
            };
            push_window_shadow(
                out,
                &mut chrome.shadows,
                shadow_outer,
                is_focused,
                is_light,
                shadow_strength,
                scale,
            );
        }
    }
}

/// Renders a lightweight 4-layer soft drop shadow around a floating window matching the Mockups.
fn push_window_shadow(
    out: &mut Vec<VexelRenderElement>,
    buffers: &mut [SolidColorBuffer; 4],
    outer: Rectangle<i32, Logical>,
    is_focused: bool,
    is_light: bool,
    shadow_strength: f32,
    scale: Scale<f64>,
) {
    let base = shadow_strength.clamp(0.08, 0.85) * if is_focused { 1.0 } else { 0.62 };
    let (r, g, b) = if is_light {
        (0.06, 0.09, 0.16) // rgba(15, 23, 42, ...)
    } else {
        (0.01, 0.02, 0.05) // deep ink shadow
    };
    let layers: &[(i32, i32, f32)] = if is_focused {
        &[(4, 3, 0.24), (10, 6, 0.16), (18, 10, 0.10), (28, 15, 0.055)]
    } else {
        &[(3, 2, 0.20), (8, 4, 0.12), (14, 7, 0.065)]
    };

    for (idx, &(spread, y_off, weight)) in layers.iter().enumerate() {
        let a = (base * weight * 1.45).clamp(0.01, 0.45);
        let rect = Rectangle::new(
            (outer.loc.x - spread, outer.loc.y - spread / 2 + y_off).into(),
            (outer.size.w + spread * 2, outer.size.h + spread + y_off / 2).into(),
        );
        push_solid_cached(out, &mut buffers[idx], rect, [r, g, b, a], scale);
    }
}

fn push_border_frame(
    out: &mut Vec<VexelRenderElement>,
    buffers: &mut [SolidColorBuffer; 4],
    r: Rectangle<i32, Logical>,
    bw: i32,
    col: [f32; 4],
    scale: Scale<f64>,
) {
    push_solid_cached(
        out,
        &mut buffers[0],
        Rectangle::new(
            (r.loc.x - bw, r.loc.y - bw).into(),
            (r.size.w + bw * 2, bw).into(),
        ),
        col,
        scale,
    );
    push_solid_cached(
        out,
        &mut buffers[1],
        Rectangle::new(
            (r.loc.x - bw, r.loc.y + r.size.h).into(),
            (r.size.w + bw * 2, bw).into(),
        ),
        col,
        scale,
    );
    push_solid_cached(
        out,
        &mut buffers[2],
        Rectangle::new((r.loc.x - bw, r.loc.y).into(), (bw, r.size.h).into()),
        col,
        scale,
    );
    push_solid_cached(
        out,
        &mut buffers[3],
        Rectangle::new((r.loc.x + r.size.w, r.loc.y).into(), (bw, r.size.h).into()),
        col,
        scale,
    );
}

/// Captures an offscreen live RGBA thumbnail (`<= max_w x max_h`) for a single visible window.
pub fn capture_window_rgba_thumb(
    renderer: &mut GlesRenderer,
    state: &VexelState,
    id: u64,
    max_w: f64,
    max_h: f64,
) -> Option<(u32, u32, Vec<u8>)> {
    let window = state.find_window_by_id(id)?;
    if state.window_is_minimized(&window) {
        return None;
    }
    let geo = window.geometry();
    if geo.size.w <= 0 || geo.size.h <= 0 {
        return None;
    }
    let scale_f = (max_w / geo.size.w as f64)
        .min(max_h / geo.size.h as f64)
        .clamp(0.05, 1.0);
    let tw = ((geo.size.w as f64 * scale_f).round() as i32).clamp(24, max_w as i32);
    let th = ((geo.size.h as f64 * scale_f).round() as i32).clamp(16, max_h as i32);
    let scale = Scale::from(scale_f);

    let render_loc =
        Point::<i32, Logical>::from((-geo.loc.x, -geo.loc.y)).to_physical_precise_round(scale);
    let elems = window.render_elements::<VexelRenderElement>(renderer, render_loc, scale, 1.0);
    if elems.is_empty() {
        return None;
    }

    let mut rbuf: GlesRenderbuffer =
        Offscreen::<GlesRenderbuffer>::create_buffer(renderer, Fourcc::Abgr8888, (tw, th).into())
            .ok()?;
    let mut fb = renderer.bind(&mut rbuf).ok()?;
    let mut tracker = OutputDamageTracker::new((tw, th), scale, Transform::Normal);
    tracker
        .render_output(renderer, &mut fb, 0, &elems, state.bg_clear_color())
        .ok()?;
    let region = Rectangle::from_size((tw, th).into());
    let mapping = renderer
        .copy_framebuffer(&fb, region, Fourcc::Abgr8888)
        .ok()?;
    let pixels = renderer.map_texture(&mapping).ok()?;
    let expected = (tw as usize) * (th as usize) * 4;
    if pixels.len() >= expected {
        Some((tw as u32, th as u32, pixels[..expected].to_vec()))
    } else {
        None
    }
}

/// Fulfills a queued `CaptureWindowThumbnail` IPC request by writing a `VXSH` file atomically.
pub fn fulfill_pending_window_thumb(renderer: &mut GlesRenderer, state: &mut VexelState) {
    let Some((id, path)) = state.pending_window_thumb.take() else {
        return;
    };
    let Some((tw, th, rgba)) = capture_window_rgba_thumb(renderer, state, id, 224.0, 132.0) else {
        return;
    };
    let mut out = Vec::with_capacity(12 + rgba.len());
    out.extend_from_slice(b"VXSH");
    out.extend_from_slice(&tw.to_le_bytes());
    out.extend_from_slice(&th.to_le_bytes());
    out.extend_from_slice(&rgba);
    let tmp = path.with_extension("vxsh.tmp");
    if std::fs::write(&tmp, &out).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Captures offscreen live RGBA thumbnails (`<= 224x132`) for visible windows in the active Alt+Tab switcher.
pub fn capture_missing_alt_tab_thumbs(renderer: &mut GlesRenderer, state: &mut VexelState) {
    let Some(ref at) = state.alt_tab else {
        return;
    };
    let needed: Vec<u64> = at
        .entries
        .iter()
        .filter(|e| !e.minimized && !state.alt_tab_thumbs.contains_key(&e.id))
        .map(|e| e.id)
        .collect();
    if needed.is_empty() {
        return;
    }

    for id in needed {
        // Mark as attempted so failed/empty windows never retry GLES offscreen allocation every frame
        state.alt_tab_thumbs.insert(id, None);
        if let Some(thumb) = capture_window_rgba_thumb(renderer, state, id, 224.0, 132.0) {
            state.alt_tab_thumbs.insert(id, Some(thumb));
        }
    }
}

/// Renders the Windows-style Alt+Tab / Super+Tab MRU Window Switcher centered on the active output.
pub fn push_alt_tab_overlay(
    out: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    target_output: &Output,
    origin_offset: Point<i32, Logical>,
    scale: Scale<f64>,
) {
    let Some(at) = state.alt_tab.clone() else {
        return;
    };
    if at.entries.is_empty() {
        return;
    }

    let out_geo = state.output_geometry_or_default(Some(target_output));
    let is_light = state.theme.meta.appearance == Appearance::Light;
    let shadow_strength = state.theme.effects.shadow_strength;

    let cache_key = AltTabCacheKey {
        selected: at.selected,
        hold_logo: at.hold_logo,
        theme_id: state.theme.meta.id.clone(),
        out_w: out_geo.size.w,
        out_h: out_geo.size.h,
        multi_output: state.outputs.len() > 1,
        thumb_count: state.alt_tab_thumbs.len(),
        entries: at
            .entries
            .iter()
            .map(|e| {
                (
                    e.id,
                    e.title.clone(),
                    e.app_id.clone(),
                    e.minimized,
                    e.output.clone(),
                )
            })
            .collect(),
    };

    let needs_rebuild = state
        .alt_tab_cache
        .as_ref()
        .map(|c| c.key != cache_key)
        .unwrap_or(true);

    if needs_rebuild {
        const S: i32 = 2;
        let s = S as f32;

        let max_cards = at.entries.len().min(6);
        let card_w_log: i32 = 168;
        let card_h_log: i32 = 128;
        let gap_log: i32 = 10;
        let pad_log: i32 = 16;
        let header_log: i32 = 34;
        let footer_log: i32 = 24;

        let raw_w =
            pad_log * 2 + (max_cards as i32) * card_w_log + ((max_cards as i32) - 1) * gap_log;
        let panel_w_log = raw_w.clamp(340, (out_geo.size.w - 48).max(340));
        let panel_h_log = header_log + card_h_log + footer_log + pad_log * 2;

        let buf_w = (panel_w_log * S) as u32;
        let buf_h = (panel_h_log * S) as u32;
        let Some(mut canvas) = Canvas::new(buf_w, buf_h) else {
            return;
        };

        let is_fluent = state.theme.effects.blur_radius > 0;
        let c_bg_raw = Color::from_hex_or(&state.theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let c_bg = if is_fluent {
            c_bg_raw.with_alpha(232)
        } else {
            c_bg_raw.with_alpha(248)
        };
        let c_surf = Color::from_hex_or(&state.theme.colors.surface, Color::rgba(28, 33, 44, 255));
        let c_border = if is_fluent {
            Color::rgba(158, 184, 236, 76)
        } else {
            Color::from_hex_or(&state.theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let c_accent =
            Color::from_hex_or(&state.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_text = Color::from_hex_or(&state.theme.colors.text_primary, Color::WHITE);
        let c_sec = Color::from_hex_or(
            &state.theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let c_muted = Color::from_hex_or(
            &state.theme.colors.text_muted,
            Color::rgba(104, 114, 134, 255),
        );

        let ui_font = state.theme.typography.ui_font.clone();
        let mono_font = state.theme.typography.mono_font.clone();
        let radius = (state.theme.geometry.popover_radius as f32 * s).max(10.0);

        canvas.clear(Color::TRANSPARENT);
        let (target_wp_w, target_wp_h) = wallpaper_px_size(out_geo.size, scale);
        let blurred_at = if is_fluent {
            state
                .blurred_wallpaper_cache
                .iter()
                .find(|(k, _)| {
                    k.theme_id == state.theme.meta.id
                        && k.width == target_wp_w
                        && k.height == target_wp_h
                })
                .or_else(|| {
                    state
                        .blurred_wallpaper_cache
                        .iter()
                        .find(|(k, _)| k.theme_id == state.theme.meta.id)
                })
                .map(|(_, c)| c)
        } else {
            None
        };
        if let Some(blurred_wp) = blurred_at {
            let ow = out_geo.size.w.max(1) as f32;
            let oh = out_geo.size.h.max(1) as f32;
            let cx0 = ((out_geo.size.w - panel_w_log) / 2) as f32;
            let cy0 = ((out_geo.size.h - panel_h_log) / 2) as f32;
            canvas.fill_frosted_backdrop(
                blurred_wp,
                (cx0 / ow).clamp(0.0, 1.0),
                (cy0 / oh).clamp(0.0, 1.0),
                ((cx0 + panel_w_log as f32) / ow).clamp(0.0, 1.0),
                ((cy0 + panel_h_log as f32) / oh).clamp(0.0, 1.0),
                c_bg,
                radius,
                true,
            );
        } else {
            canvas.fill_rounded_rect(0.0, 0.0, buf_w as f32, buf_h as f32, radius, c_bg);
        }
        canvas.stroke_rounded_rect(
            0.0,
            0.0,
            buf_w as f32,
            buf_h as f32,
            radius,
            (1.5 * s).max(2.0),
            c_border,
        );

        // Header: full selected window title (+ pagination counter if > 6 windows)
        let sel_entry = &at.entries[at.selected.min(at.entries.len() - 1)];
        let header_title = if at.entries.len() > max_cards {
            format!(
                "{}  ({}/{})",
                sel_entry.title,
                at.selected + 1,
                at.entries.len()
            )
        } else {
            sel_entry.title.clone()
        };
        let pad = pad_log as f32 * s;
        let hdr_h = header_log as f32 * s;
        state.text_engine.draw_text_ellipsized(
            &mut canvas,
            &header_title,
            pad as i32,
            (pad * 0.5) as i32,
            (buf_w as f32 - pad * 2.0) as i32,
            hdr_h as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: 14.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Center,
            },
        );

        // Visible slice centered around selected item if > max_cards windows
        let start = if at.entries.len() <= max_cards {
            0
        } else {
            at.selected
                .saturating_sub(max_cards / 2)
                .min(at.entries.len() - max_cards)
        };
        let slice = &at.entries[start..start + max_cards];
        let has_more_left = start > 0;
        let has_more_right = start + max_cards < at.entries.len();

        let inner_w = buf_w as f32 - pad * 2.0;
        let gap = gap_log as f32 * s;
        let cw = ((inner_w - gap * (slice.len().saturating_sub(1)) as f32)
            / slice.len().max(1) as f32)
            .min(card_w_log as f32 * s);
        let total_row_w = cw * slice.len() as f32 + gap * slice.len().saturating_sub(1) as f32;
        let row_x0 = (buf_w as f32 - total_row_w) * 0.5;
        let row_y = pad * 0.5 + hdr_h + 4.0 * s;
        let ch = card_h_log as f32 * s;

        // Subtle left / right overflow chevrons when more than `max_cards` windows exist
        let mid_y = row_y + ch * 0.5;
        let chev_h = 8.0 * s;
        let chev_w = 5.0 * s;
        if has_more_left {
            let cx = (pad * 0.5).max(6.0 * s);
            canvas.draw_polyline_aa(
                &[
                    (cx + chev_w * 0.5, mid_y - chev_h),
                    (cx - chev_w * 0.5, mid_y),
                    (cx + chev_w * 0.5, mid_y + chev_h),
                ],
                2.0 * s,
                c_accent,
            );
        }
        if has_more_right {
            let cx = (buf_w as f32 - pad * 0.5).min(buf_w as f32 - 6.0 * s);
            canvas.draw_polyline_aa(
                &[
                    (cx - chev_w * 0.5, mid_y - chev_h),
                    (cx + chev_w * 0.5, mid_y),
                    (cx - chev_w * 0.5, mid_y + chev_h),
                ],
                2.0 * s,
                c_accent,
            );
        }

        for (i, entry) in slice.iter().enumerate() {
            let abs_idx = start + i;
            let is_sel = abs_idx == at.selected;
            let cx = row_x0 + i as f32 * (cw + gap);

            let card_bg = if is_sel {
                c_accent.with_alpha(if is_light { 36 } else { 54 })
            } else {
                c_surf.with_alpha(if is_fluent { 196 } else { 245 })
            };
            canvas.fill_rounded_rect(cx, row_y, cw, ch, 8.0 * s, card_bg);
            canvas.stroke_rounded_rect(
                cx,
                row_y,
                cw,
                ch,
                8.0 * s,
                if is_sel { 2.0 * s } else { 1.0 },
                if is_sel { c_accent } else { c_border },
            );

            // Live Thumbnail Preview well (or app badge fallback for minimized windows)
            let prev_x = cx + 8.0 * s;
            let prev_y = row_y + 8.0 * s;
            let prev_w = (cw - 16.0 * s).max(24.0);
            let prev_h = 78.0 * s;
            let well_bg = if is_light {
                Color::rgba(15, 23, 42, 18)
            } else {
                Color::rgba(8, 10, 16, 175)
            };
            canvas.fill_rounded_rect(prev_x, prev_y, prev_w, prev_h, 6.0 * s, well_bg);

            let badge = app_badge_label(&entry.app_id, &entry.title);
            let badge_fg = if is_sel {
                Color::from_hex_or(&state.theme.colors.accent_text, Color::WHITE)
            } else {
                c_accent
            };

            if let Some(Some((tw, th, rgba))) = state.alt_tab_thumbs.get(&entry.id) {
                let fit = (prev_w / (*tw as f32)).min(prev_h / (*th as f32));
                let dw = ((*tw as f32) * fit).round().clamp(16.0, prev_w) as i32;
                let dh = ((*th as f32) * fit).round().clamp(12.0, prev_h) as i32;
                let dx = (prev_x + (prev_w - dw as f32) * 0.5).round() as i32;
                let dy = (prev_y + (prev_h - dh as f32) * 0.5).round() as i32;
                canvas.draw_rgba_rounded(rgba, *tw, *th, dx, dy, dw, dh, 5.0 * s);

                // Compact corner app icon (or badge pill) over the live preview
                let corner = 20.0 * s;
                if let Some(icon) = state.app_icon(&entry.app_id, corner.round() as u32) {
                    let (dw, dh) = fit_icon(icon.width, icon.height, corner.round() as u32);
                    let ix = (prev_x + prev_w - corner - 5.0 * s + (corner - dw as f32) * 0.5)
                        .round() as i32;
                    let iy = (prev_y + prev_h - corner - 5.0 * s + (corner - dh as f32) * 0.5)
                        .round() as i32;
                    canvas.draw_rgba_scaled_smooth(
                        &icon.rgba,
                        icon.width,
                        icon.height,
                        ix,
                        iy,
                        dw,
                        dh,
                    );
                } else {
                    let pill_w = 24.0 * s;
                    let pill_h = 16.0 * s;
                    let pill_x = prev_x + prev_w - pill_w - 4.0 * s;
                    let pill_y = prev_y + prev_h - pill_h - 4.0 * s;
                    canvas.fill_rounded_rect(
                        pill_x,
                        pill_y,
                        pill_w,
                        pill_h,
                        4.0 * s,
                        if is_sel {
                            c_accent
                        } else {
                            c_bg.with_alpha(220)
                        },
                    );
                    state.text_engine.draw_text(
                        &mut canvas,
                        &badge,
                        pill_x as i32,
                        pill_y as i32,
                        pill_w as i32,
                        pill_h as i32,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: 9.0 * s,
                            bold: true,
                            color: if is_sel { badge_fg } else { c_text },
                            align: TextAlign::Center,
                        },
                    );
                }
            } else if let Some(icon) = state.app_icon(&entry.app_id, (40.0 * s).round() as u32) {
                // Minimized / no thumbnail: large centered app icon
                let (dw, dh) = fit_icon(icon.width, icon.height, (40.0 * s).round() as u32);
                let ix = (prev_x + (prev_w - dw as f32) * 0.5).round() as i32;
                let iy = (prev_y + (prev_h - dh as f32) * 0.5).round() as i32;
                canvas.draw_rgba_scaled_smooth(&icon.rgba, icon.width, icon.height, ix, iy, dw, dh);
            } else {
                // Large centered app badge fallback
                let b_sz = 36.0 * s;
                let bx = prev_x + (prev_w - b_sz) * 0.5;
                let by = prev_y + (prev_h - b_sz) * 0.5;
                canvas.fill_rounded_rect(
                    bx,
                    by,
                    b_sz,
                    b_sz,
                    8.0 * s,
                    if is_sel {
                        c_accent
                    } else {
                        c_accent.with_alpha(38)
                    },
                );
                state.text_engine.draw_text(
                    &mut canvas,
                    &badge,
                    bx as i32,
                    by as i32,
                    b_sz as i32,
                    b_sz as i32,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: 13.5 * s,
                        bold: true,
                        color: badge_fg,
                        align: TextAlign::Center,
                    },
                );
            }

            // Window short label
            let lbl_y = prev_y + prev_h + 6.0 * s;
            state.text_engine.draw_text(
                &mut canvas,
                &entry.title,
                (cx + 6.0 * s) as i32,
                lbl_y as i32,
                (cw - 12.0 * s) as i32,
                (17.0 * s) as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.0 * s,
                    bold: is_sel,
                    color: if is_sel { c_text } else { c_sec },
                    align: TextAlign::Center,
                },
            );

            let min_lbl = vexel_i18n::t("ux.alttab_minimized");
            let desk_tag = if entry.desktop != state.active_desktop {
                format!("D{}", entry.desktop)
            } else {
                String::new()
            };
            let sub = if entry.minimized {
                if desk_tag.is_empty() {
                    min_lbl
                } else {
                    format!("{min_lbl} · {desk_tag}")
                }
            } else if !desk_tag.is_empty() && state.outputs.len() > 1 && !entry.output.is_empty() {
                format!("{} · {} · {}", entry.app_id, entry.output, desk_tag)
            } else if !desk_tag.is_empty() {
                format!("{} · {}", entry.app_id, desk_tag)
            } else if state.outputs.len() > 1 && !entry.output.is_empty() {
                format!("{} · {}", entry.app_id, entry.output)
            } else {
                entry.app_id.clone()
            };
            state.text_engine.draw_text_ellipsized(
                &mut canvas,
                &sub,
                (cx + 6.0 * s) as i32,
                (lbl_y + 16.0 * s) as i32,
                (cw - 12.0 * s) as i32,
                (13.0 * s) as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: 9.0 * s,
                    bold: false,
                    color: c_muted,
                    align: TextAlign::Center,
                },
            );
        }

        // Footer shortcut hints (localized)
        let hint = vexel_i18n::t("ux.alttab_hint");
        state.text_engine.draw_text_ellipsized(
            &mut canvas,
            &hint,
            pad as i32,
            (buf_h as f32 - footer_log as f32 * s - 4.0 * s) as i32,
            (buf_w as f32 - pad * 2.0) as i32,
            (footer_log as f32 * s) as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: 10.0 * s,
                bold: false,
                color: c_muted,
                align: TextAlign::Center,
            },
        );

        let mem = MemoryRenderBuffer::from_slice(
            canvas.as_rgba_bytes(),
            Fourcc::Abgr8888,
            (buf_w as i32, buf_h as i32),
            S,
            Transform::Normal,
            None,
        );
        let shadows = state
            .alt_tab_cache
            .take()
            .map(|c| c.shadows)
            .unwrap_or_default();
        state.alt_tab_cache = Some(AltTabCache {
            key: cache_key,
            buffer: mem,
            panel_size: Size::from((panel_w_log, panel_h_log)),
            shadows,
        });
    }

    if let Some(cached) = state.alt_tab_cache.as_mut() {
        let draw_loc = Point::from((
            out_geo.loc.x - origin_offset.x + (out_geo.size.w - cached.panel_size.w) / 2,
            out_geo.loc.y - origin_offset.y + (out_geo.size.h - cached.panel_size.h) / 2,
        ));

        if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            draw_loc.to_physical_precise_round::<_, i32>(scale).to_f64(),
            &cached.buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(VexelRenderElement::Memory(elem));
        }
        // Recess shadow slightly inside rounded popover corners so square shadow ears never peek out
        let r_inset = 5;
        let shadow_rect = Rectangle::new(
            (draw_loc.x + r_inset, draw_loc.y + r_inset).into(),
            (
                (cached.panel_size.w - r_inset * 2).max(1),
                (cached.panel_size.h - r_inset * 2).max(1),
            )
                .into(),
        );
        push_window_shadow(
            out,
            &mut cached.shadows,
            shadow_rect,
            true,
            is_light,
            shadow_strength,
            scale,
        );
    }
}

/// Hit-tests the centered Alt+Tab overlay for mouse hover & click selection.
/// Returns `None` if pointer is outside the panel, `Some(Some(entry_idx))` if over a card,
/// or `Some(None)` if inside the panel chrome between cards.
pub fn alt_tab_hit_test(state: &VexelState, pos: Point<f64, Logical>) -> Option<Option<usize>> {
    let at = state.alt_tab.as_ref()?;
    if at.entries.is_empty() {
        return None;
    }
    let out = state.active_output()?;
    let out_geo = state.output_geometry_or_default(Some(&out));

    let max_cards = at.entries.len().min(6);
    let card_w_log: i32 = 168;
    let card_h_log: i32 = 128;
    let gap_log: i32 = 10;
    let pad_log: i32 = 16;
    let header_log: i32 = 34;
    let footer_log: i32 = 24;

    let raw_w = pad_log * 2 + (max_cards as i32) * card_w_log + ((max_cards as i32) - 1) * gap_log;
    let panel_w_log = raw_w.clamp(340, (out_geo.size.w - 48).max(340));
    let panel_h_log = header_log + card_h_log + footer_log + pad_log * 2;

    let panel_x = out_geo.loc.x + (out_geo.size.w - panel_w_log) / 2;
    let panel_y = out_geo.loc.y + (out_geo.size.h - panel_h_log) / 2;
    let lx = pos.x - panel_x as f64;
    let ly = pos.y - panel_y as f64;
    if lx < 0.0 || ly < 0.0 || lx > panel_w_log as f64 || ly > panel_h_log as f64 {
        return None;
    }

    let start = if at.entries.len() <= max_cards {
        0
    } else {
        at.selected
            .saturating_sub(max_cards / 2)
            .min(at.entries.len() - max_cards)
    };
    let slice_len = max_cards;
    let inner_w = (panel_w_log - pad_log * 2) as f64;
    let gap = gap_log as f64;
    let cw = ((inner_w - gap * (slice_len.saturating_sub(1)) as f64) / slice_len.max(1) as f64)
        .min(card_w_log as f64);
    let total_row_w = cw * slice_len as f64 + gap * slice_len.saturating_sub(1) as f64;
    let row_x0 = (panel_w_log as f64 - total_row_w) * 0.5;
    let row_y = pad_log as f64 * 0.5 + header_log as f64 + 4.0;
    let ch = card_h_log as f64;

    if ly >= row_y && ly <= row_y + ch {
        for i in 0..slice_len {
            let cx = row_x0 + i as f64 * (cw + gap);
            if lx >= cx && lx <= cx + cw {
                return Some(Some(start + i));
            }
        }
    }
    Some(None)
}

pub fn push_snap_preview_at(
    out: &mut Vec<VexelRenderElement>,
    state: &mut VexelState,
    output: &Output,
    zone: SnapZone,
    origin_offset: Point<i32, Logical>,
    scale: Scale<f64>,
) {
    let pad = 8;
    let full = state.snap_zone_outer_rect_for(Some(output), zone);
    let draw_loc = full.loc - origin_offset;
    let preview = Rectangle::new(
        (draw_loc.x + pad, draw_loc.y + pad).into(),
        (
            (full.size.w - pad * 2).max(16),
            (full.size.h - pad * 2).max(16),
        )
            .into(),
    );

    let accent = color_or(&state.theme.colors.accent, [0.3, 0.55, 0.96, 1.0]);
    push_border_frame(
        out,
        &mut state.snap_preview_buffers.borders,
        preview,
        2,
        accent,
        scale,
    );
    push_solid_cached(
        out,
        &mut state.snap_preview_buffers.fill,
        preview,
        with_alpha(accent, 0.18),
        scale,
    );
}

pub fn push_snap_preview(
    out: &mut Vec<VexelRenderElement>,
    state: &mut VexelState,
    output: &Output,
    zone: SnapZone,
    scale: Scale<f64>,
) {
    let out_origin = state.output_geometry_or_default(Some(output)).loc;
    push_snap_preview_at(out, state, output, zone, out_origin, scale);
}

pub fn push_snap_divider(
    out: &mut Vec<VexelRenderElement>,
    state: &mut VexelState,
    output: &Output,
    origin_offset: Point<i32, Logical>,
    scale: Scale<f64>,
) {
    let Some((div_x, area_y, area_h, _, _)) = state.snap_group_on_output(output) else {
        return;
    };
    let hovered = state.snap_divider_hovered.as_deref() == Some(output.name().as_str());
    let accent = color_or(&state.theme.colors.accent, [0.3, 0.55, 0.96, 1.0]);
    if hovered {
        let rect = Rectangle::new(
            (div_x - origin_offset.x - 2, area_y - origin_offset.y).into(),
            (4, area_h.max(1)).into(),
        );
        push_solid_cached(
            out,
            &mut state.snap_divider_buf,
            rect,
            with_alpha(accent, 0.85),
            scale,
        );
    } else {
        // Subtle resting grab-handle pill at vertical center so snap-group resizing is discoverable
        let pill_h = 56.min(area_h.max(1));
        let pill_y = area_y - origin_offset.y + (area_h - pill_h) / 2;
        let rect = Rectangle::new(
            (div_x - origin_offset.x - 2, pill_y).into(),
            (4, pill_h).into(),
        );
        let muted = color_or(&state.theme.colors.border_active, accent);
        push_solid_cached(
            out,
            &mut state.snap_divider_buf,
            rect,
            with_alpha(muted, 0.36),
            scale,
        );
    }
}

pub fn push_monitor_seam(
    out: &mut Vec<VexelRenderElement>,
    state: &mut VexelState,
    seam_idx: usize,
    x: i32,
    height: i32,
    scale: Scale<f64>,
) {
    let col = color_or(&state.theme.colors.border_active, [0.3, 0.55, 0.96, 1.0]);
    if state.seam_buffers.len() <= seam_idx {
        state
            .seam_buffers
            .resize_with(seam_idx + 1, SolidColorBuffer::default);
    }
    push_solid_cached(
        out,
        &mut state.seam_buffers[seam_idx],
        Rectangle::new((x - 1, 0).into(), (2, height.max(1)).into()),
        with_alpha(col, 0.45),
        scale,
    );
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn test_theme() -> Theme {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../themes/catppuccin-mocha.toml");
        Theme::from_file(path).expect("load catppuccin-mocha test theme")
    }

    #[test]
    fn rounded_titlebar_aligns_seamlessly_with_outer_side_borders() {
        let theme = test_theme();
        let client_loc = Point::from((120, 80));
        let client_size = Size::from((640, 420));
        let layout = compute_titlebar_layout(client_loc, client_size, &theme);

        for bw in [1, 2] {
            let g = compute_titlebar_chrome_geometry(&layout, false, 8, bw);
            assert!(g.rounded);
            assert_eq!(g.border_pad, bw);
            // Horizontal edges of the rounded titlebar canvas match the outer side borders exactly.
            assert_eq!(g.canvas_rect.loc.x, layout.outer.loc.x - bw);
            assert_eq!(
                g.canvas_rect.loc.x + g.canvas_rect.size.w,
                layout.outer.loc.x + layout.outer.size.w + bw
            );
            // Vertical seam: titlebar canvas ends right where the solid side borders begin (zero overlap).
            assert_eq!(g.canvas_rect.loc.y, layout.outer.loc.y - bw);
            assert_eq!(g.canvas_rect.loc.y + g.canvas_rect.size.h, g.side_y);
            assert_eq!(g.side_y, client_loc.y);
            assert_eq!(
                g.side_y + g.side_h,
                layout.outer.loc.y + layout.outer.size.h
            );
        }
    }

    #[test]
    fn snapped_or_square_titlebar_uses_unpadded_canvas_and_full_side_borders() {
        let theme = test_theme();
        let layout = compute_titlebar_layout((100, 60).into(), (500, 300).into(), &theme);

        for (snapped, radius) in [(true, 8), (false, 0), (false, 1)] {
            let g = compute_titlebar_chrome_geometry(&layout, snapped, radius, 1);
            assert!(!g.rounded);
            assert_eq!(g.border_pad, 0);
            assert_eq!(g.canvas_rect, layout.titlebar);
            assert_eq!(g.side_y, layout.outer.loc.y);
            assert_eq!(g.side_h, layout.outer.size.h);
        }
    }
}
