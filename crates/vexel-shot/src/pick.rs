//! `vexel-shot --pick-source`: asks what to share, for screen sharing in video calls.
//!
//! xdg-desktop-portal-wlr runs this as its chooser and reads one line from stdout:
//! `Monitor: <output name>` or `Window: <ext-foreign-toplevel-list identifier>`. No line
//! means the user declined.

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use vexel_protocol::{Appearance, IpcMethod, OutputInfo, Theme, WindowInfo};
use vexel_ui::{
    scale_logical_u32, AxisInput, Canvas, Color, IconLoader, IconPixmap, ScrollAccumulator,
    TextAlign, TextEngine, TextStyle, UiRect, UI_LAYOUT_SCALE,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::capture::{call_wm, capture_to_file, query_wm_theme};

const BTN_LEFT: u32 = 0x110;
const DIALOG_W: f32 = 760.0;
const MAX_DIALOG_H: f32 = 600.0;
const PAD: f32 = 20.0;
const HEADER_H: f32 = 64.0;
const FOOTER_H: f32 = 62.0;
const COLUMNS: usize = 3;
const GAP: f32 = 12.0;
const CARD_W: f32 = (DIALOG_W - 2.0 * PAD - GAP * (COLUMNS as f32 - 1.0)) / COLUMNS as f32;
const THUMB_H: f32 = 122.0;
const CARD_H: f32 = THUMB_H + 44.0;
const SECTION_H: f32 = 28.0;

struct Picture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[derive(Default)]
struct Source {
    /// The line the portal understands.
    answer: String,
    label: String,
    app_id: Option<String>,
    picture: Option<Picture>,
    /// Only non-minimized windows have a preview to fetch after showing the dialog.
    preview_id: Option<u64>,
}

/// The monitors come first, then the windows.
struct Sources {
    all: Vec<Source>,
    monitors: usize,
}

fn monitor_source(output: &OutputInfo) -> Source {
    Source {
        answer: format!("Monitor: {}", output.name),
        label: format!("{} · {} × {}", output.name, output.width, output.height),
        ..Source::default()
    }
}

/// `None` for a window the portal could not find again.
fn window_source(window: &WindowInfo) -> Option<Source> {
    if window.toplevel_id.is_empty() {
        return None;
    }
    let title = window.title.trim();
    Some(Source {
        answer: format!("Window: {}", window.toplevel_id),
        label: if title.is_empty() {
            window.app_id.clone()
        } else {
            title.to_string()
        },
        app_id: Some(window.app_id.clone()),
        picture: None,
        preview_id: (!window.minimized).then_some(window.id),
    })
}

fn collect_sources(dir: Option<&Path>) -> Sources {
    let outputs: Vec<OutputInfo> = call_wm(IpcMethod::ListOutputs).unwrap_or_default();
    let mut windows: Vec<WindowInfo> = call_wm(IpcMethod::ListWindows).unwrap_or_default();
    // Newest first: what was just opened is most likely what is to be shown.
    windows.sort_by_key(|w| std::cmp::Reverse(w.id));

    let mut all = Vec::new();
    for output in &outputs {
        let mut source = monitor_source(output);
        source.picture = dir.and_then(|dir| {
            take_picture(dir, all.len(), |path| IpcMethod::CaptureScreen {
                path,
                output: Some(output.name.clone()),
            })
        });
        all.push(source);
    }
    let monitors = all.len();
    all.extend(windows.iter().filter_map(window_source));
    Sources { all, monitors }
}

// A late reply to a timed-out capture must never become another card's picture.
fn take_picture(
    dir: &Path,
    index: usize,
    request: impl FnOnce(String) -> IpcMethod,
) -> Option<Picture> {
    let path = dir.join(format!("{index}.vxsh"));
    let frame = capture_to_file(&path, request, Duration::from_millis(400))?;
    // A 4K monitor is far more than a card shows.
    let (max_w, max_h) = (CARD_W as u32 * 2, THUMB_H as u32 * 2);
    if frame.width <= max_w && frame.height <= max_h {
        return Some(Picture {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        });
    }
    let full = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)?;
    let ratio = (max_w as f32 / full.width() as f32).min(max_h as f32 / full.height() as f32);
    let small = image::imageops::thumbnail(
        &full,
        ((full.width() as f32 * ratio) as u32).max(1),
        ((full.height() as f32 * ratio) as u32).max(1),
    );
    Some(Picture {
        width: small.width(),
        height: small.height(),
        rgba: small.into_raw(),
    })
}

/// Where everything goes, at scale 1 and not scrolled.
struct Layout {
    cards: Vec<UiRect>,
    /// Headings: y and whether it is the one of the monitors.
    sections: Vec<(f32, bool)>,
    content_h: f32,
}

fn layout(monitors: usize, total: usize) -> Layout {
    let mut cards = Vec::with_capacity(total);
    let mut sections = Vec::new();
    let mut y = 8.0;
    for (count, is_monitors) in [(monitors, true), (total - monitors, false)] {
        if count == 0 {
            continue;
        }
        sections.push((y, is_monitors));
        y += SECTION_H;
        for i in 0..count {
            cards.push(UiRect {
                x: PAD + (i % COLUMNS) as f32 * (CARD_W + GAP),
                y: y + (i / COLUMNS) as f32 * (CARD_H + GAP),
                w: CARD_W,
                h: CARD_H,
            });
        }
        y += count.div_ceil(COLUMNS) as f32 * (CARD_H + GAP);
    }
    Layout {
        cards,
        sections,
        content_h: y,
    }
}

/// The card an arrow key leads to from `from`.
fn neighbour(cards: &[UiRect], from: Option<usize>, key: Keysym) -> Option<usize> {
    let last = cards.len().checked_sub(1)?;
    let Some(from) = from else {
        return Some(if key == Keysym::End { last } else { 0 });
    };
    let here = cards.get(from)?;
    let in_row = |y: f32| {
        // The card of that row that is closest to this column.
        (0..cards.len())
            .filter(|&i| cards[i].y == y)
            .min_by_key(|&i| (cards[i].x - here.x).abs() as i32)
    };
    let to = match key {
        Keysym::Left => from.checked_sub(1),
        Keysym::Right => Some(from + 1),
        Keysym::Home => Some(0),
        Keysym::End => Some(last),
        Keysym::Down => cards[from..]
            .iter()
            .find(|c| c.y > here.y)
            .and_then(|c| in_row(c.y)),
        Keysym::Up => cards[..from]
            .iter()
            .rev()
            .find(|c| c.y < here.y)
            .and_then(|c| in_row(c.y)),
        _ => None,
    };
    Some(to.filter(|&i| i <= last).unwrap_or(from))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Card(usize),
    Cancel,
    Share,
}

struct PickApp {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    layer: LayerSurface,
    pool: SlotPool,
    scale: vexel_ui::SurfaceScale,
    /// Size of the surface in logical pixels.
    size: (u32, u32),
    /// Height in the units of the layout ([`DIALOG_W`] is the width).
    height: f32,
    configured: bool,
    dirty: bool,
    /// `Some(None)` once the user declined.
    done: Option<Option<usize>>,

    theme: Theme,
    sources: Sources,
    icons: Vec<Option<IconPixmap>>,
    layout: Layout,
    scroll: f32,
    wheel: ScrollAccumulator,
    selected: Option<usize>,
    hovered: Option<Hit>,
    last_click: Option<(usize, u32)>,

    text: TextEngine,
    canvas: Option<Canvas>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

impl PickApp {
    fn view_h(&self) -> f32 {
        self.height - HEADER_H - FOOTER_H
    }

    fn scroll_to(&mut self, y: f32) {
        let max = (self.layout.content_h - self.view_h()).max(0.0);
        let y = y.clamp(0.0, max);
        if y != self.scroll {
            self.scroll = y;
            self.dirty = true;
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = Some(index);
        self.dirty = true;
        let card = self.layout.cards[index];
        // The heading stays in view with the first row.
        if card.y - SECTION_H - 8.0 < self.scroll {
            self.scroll_to(card.y - SECTION_H - 8.0);
        } else if card.y + card.h + GAP > self.scroll + self.view_h() {
            self.scroll_to(card.y + card.h + GAP - self.view_h());
        }
    }

    fn share_rect(&self) -> UiRect {
        UiRect {
            x: DIALOG_W - PAD - 150.0,
            y: self.height - 48.0,
            w: 150.0,
            h: 34.0,
        }
    }

    fn cancel_rect(&self) -> UiRect {
        UiRect {
            x: DIALOG_W - PAD - 150.0 - 10.0 - 114.0,
            y: self.height - 48.0,
            w: 114.0,
            h: 34.0,
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if self.share_rect().contains(x, y) {
            return Some(Hit::Share);
        }
        if self.cancel_rect().contains(x, y) {
            return Some(Hit::Cancel);
        }
        if y < HEADER_H || y >= HEADER_H + self.view_h() {
            return None;
        }
        let y = y - HEADER_H + self.scroll;
        let card = self.layout.cards.iter().position(|c| c.contains(x, y))?;
        Some(Hit::Card(card))
    }

    fn render(&mut self) {
        let (phys_w, phys_h) = self.scale.buffer_size(self.size.0, self.size.1);
        let s = phys_w as f32 / DIALOG_W;
        let mut canvas = match self.canvas.take() {
            Some(c) if (c.width(), c.height()) == (phys_w, phys_h) => c,
            _ => match Canvas::new(phys_w, phys_h) {
                Some(c) => c,
                None => return,
            },
        };
        let colors = &self.theme.colors;
        let c_surface = Color::from_hex_or(&colors.surface, Color::rgba(26, 30, 40, 255));
        let c_title = Color::from_hex_or(&colors.titlebar, Color::rgba(20, 24, 32, 255));
        let c_border = Color::from_hex_or(&colors.border, Color::rgba(52, 58, 74, 255));
        let c_accent = Color::from_hex_or(&colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(&colors.text_primary, Color::rgba(238, 242, 248, 255));
        let c_muted = Color::from_hex_or(&colors.text_muted, Color::rgba(112, 122, 142, 255));
        let font = Some(self.theme.typography.ui_font.as_str());
        let style = |size: f32, bold: bool, color: Color, align: TextAlign| TextStyle {
            font_family: font,
            size: size * s,
            bold,
            color,
            align,
            ..Default::default()
        };
        let (share, cancel) = (self.share_rect(), self.cancel_rect());
        let text = &mut self.text;
        let mut label = |canvas: &mut Canvas, what: &str, r: UiRect, style: TextStyle<'_>| {
            text.draw_text_ellipsized(
                canvas,
                what,
                (r.x * s) as i32,
                (r.y * s) as i32,
                (r.w * s) as i32,
                (r.h * s) as i32,
                style,
            );
        };
        let rect = |x: f32, y: f32, w: f32, h: f32| UiRect { x, y, w, h };
        let height = self.height;
        let view_h = height - HEADER_H - FOOTER_H;

        canvas.clear(Color::TRANSPARENT);
        let (w, h) = (phys_w as f32, phys_h as f32);
        canvas.fill_rounded_rect(0.0, 0.0, w, h, 12.0 * s, c_surface);

        // Cards first: header and footer cover what is scrolled out of view.
        for &(y, is_monitors) in &self.layout.sections {
            let y = HEADER_H + y - self.scroll;
            let key = if is_monitors {
                "shot.pick_monitors"
            } else {
                "shot.pick_windows"
            };
            let r = rect(PAD, y, DIALOG_W - 2.0 * PAD, SECTION_H - 6.0);
            if r.y + r.h > HEADER_H - SECTION_H && r.y < HEADER_H + view_h {
                let st = style(11.5, true, c_muted, TextAlign::Left);
                label(&mut canvas, &vexel_i18n::t(key), r, st);
            }
        }
        for (i, card) in self.layout.cards.iter().enumerate() {
            let y = HEADER_H + card.y - self.scroll;
            if y + card.h < HEADER_H || y > HEADER_H + view_h {
                continue;
            }
            let source = &self.sources.all[i];
            let selected = self.selected == Some(i);
            let hovered = self.hovered == Some(Hit::Card(i));
            let (cx, cy, cw, ch) = (card.x * s, y * s, card.w * s, card.h * s);
            let fill = if hovered { c_border } else { c_title };
            canvas.fill_rounded_rect(cx, cy, cw, ch, 8.0 * s, fill);
            let (line, line_w) = if selected {
                (c_accent, 2.0 * s)
            } else {
                (c_border, 1.0)
            };
            canvas.stroke_rounded_rect(cx, cy, cw, ch, 8.0 * s, line_w, line);

            let area = (card.w - 16.0, THUMB_H - 8.0);
            let icon = self.icons[i].as_ref();
            if let Some(pic) = &source.picture {
                let ratio = (area.0 / pic.width as f32).min(area.1 / pic.height as f32);
                let (pw, ph) = (pic.width as f32 * ratio, pic.height as f32 * ratio);
                canvas.draw_rgba_rounded(
                    &pic.rgba,
                    pic.width,
                    pic.height,
                    ((card.x + 8.0 + (area.0 - pw) / 2.0) * s) as i32,
                    ((y + 8.0 + (area.1 - ph) / 2.0) * s) as i32,
                    ((pw * s) as i32).max(1),
                    ((ph * s) as i32).max(1),
                    4.0 * s,
                );
            } else if let Some(icon) = icon {
                let side = (48.0 * s) as i32;
                canvas.draw_rgba_scaled_smooth(
                    &icon.rgba,
                    icon.width,
                    icon.height,
                    ((card.x + (card.w - 48.0) / 2.0) * s) as i32,
                    ((y + 8.0 + (area.1 - 48.0) / 2.0) * s) as i32,
                    side,
                    side,
                );
            }
            let mut text_x = card.x + 10.0;
            let line_y = y + THUMB_H + 6.0;
            if let Some(icon) = icon {
                let side = (20.0 * s) as i32;
                canvas.draw_rgba_scaled_smooth(
                    &icon.rgba,
                    icon.width,
                    icon.height,
                    (text_x * s) as i32,
                    ((line_y + 4.0) * s) as i32,
                    side,
                    side,
                );
                text_x += 28.0;
            }
            let r = rect(text_x, line_y, card.x + card.w - 10.0 - text_x, 28.0);
            let st = style(12.0, selected, c_text, TextAlign::Left);
            label(&mut canvas, &source.label, r, st);
        }

        // Header and footer.
        let head = HEADER_H * s;
        canvas.fill_rounded_rect_corners(0.0, 0.0, w, head, 12.0 * s, 12.0 * s, 0.0, 0.0, c_title);
        let r = rect(PAD, 12.0, DIALOG_W - 2.0 * PAD, 22.0);
        let st = style(15.0, true, c_text, TextAlign::Left);
        label(&mut canvas, &vexel_i18n::t("shot.pick_title"), r, st);
        let r = rect(PAD, 35.0, DIALOG_W - 2.0 * PAD, 18.0);
        let st = style(12.0, false, c_muted, TextAlign::Left);
        label(&mut canvas, &vexel_i18n::t("shot.pick_hint"), r, st);
        let foot = (height - FOOTER_H) * s;
        canvas.fill_rounded_rect_corners(
            0.0,
            foot,
            w,
            h - foot,
            0.0,
            0.0,
            12.0 * s,
            12.0 * s,
            c_title,
        );
        canvas.fill_rect(0.0, head - 1.0, w, 1.0, c_border);
        canvas.fill_rect(0.0, foot, w, 1.0, c_border);
        canvas.stroke_rounded_rect(0.0, 0.0, w, h, 12.0 * s, (1.5 * s).max(1.0), c_border);

        let mut button = |canvas: &mut Canvas, r: UiRect, key: &str, fill: Color, ink: Color| {
            canvas.fill_rounded_rect(r.x * s, r.y * s, r.w * s, r.h * s, 7.0 * s, fill);
            let st = style(12.5, true, ink, TextAlign::Center);
            label(canvas, &vexel_i18n::t(key), r, st);
        };
        let hovered = self.hovered;
        let fill = if hovered == Some(Hit::Cancel) {
            c_border
        } else {
            c_surface
        };
        button(&mut canvas, cancel, "common.cancel", fill, c_text);
        let (fill, ink) = match (self.selected.is_some(), hovered == Some(Hit::Share)) {
            (false, _) => (c_surface, c_muted),
            (true, false) => (c_accent.with_alpha(225), c_accent_txt),
            (true, true) => (c_accent, c_accent_txt),
        };
        button(&mut canvas, share, "shot.pick_share", fill, ink);

        if let Ok((buffer, shm)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            (phys_w * 4) as i32,
            wl_shm::Format::Argb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm);
            let surface = self.layer.wl_surface();
            self.scale.apply(surface, self.size.0, self.size.1);
            let _ = buffer.attach_to(surface);
            surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            surface.commit();
        }
        self.canvas = Some(canvas);
        self.dirty = false;
    }
}

// A window thumbnail contains only that window, so unlike monitor captures these
// can arrive after the dialog is mapped. The WM queues one thumbnail at a time.
fn previews(
    sources: &Sources,
    dir: Option<&Path>,
    conn: &Connection,
    qh: &QueueHandle<PickApp>,
) -> mpsc::Receiver<(usize, Picture)> {
    let (tx, rx) = mpsc::channel();
    let Some(dir) = dir.map(Path::to_owned) else {
        return rx;
    };
    let jobs: Vec<_> = sources
        .all
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s.preview_id?)))
        .collect();
    if !jobs.is_empty() {
        let (conn, qh) = (conn.clone(), qh.clone());
        let _ = std::thread::Builder::new()
            .name("vexel-previews".into())
            .spawn(move || {
                for (index, id) in jobs {
                    let Some(picture) = take_picture(&dir, index, |path| {
                        IpcMethod::CaptureWindowThumbnail { id, path }
                    }) else {
                        continue;
                    };
                    if tx.send((index, picture)).is_err() {
                        break;
                    }
                    // Wake blocking_dispatch without polling while the picker is idle.
                    conn.display().sync(&qh, ());
                    let _ = conn.flush();
                }
            });
    }
    rx
}

wayland_client::delegate_noop!(PickApp: ignore wayland_client::protocol::wl_callback::WlCallback);

/// Runs the dialog and prints the choice.
pub fn run() -> Result<(), String> {
    // Keep ownership here: closing the dialog removes the directory even if the
    // worker is still waiting for the compositor to finish a capture.
    let temp = std::env::var_os("XDG_RUNTIME_DIR").and_then(|d| tempfile::tempdir_in(d).ok());
    let dir = temp.as_ref().map(tempfile::TempDir::path);
    let sources = collect_sources(dir);
    if sources.all.is_empty() {
        return Err("the compositor names no monitor and no window".into());
    }
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut queue) = registry_queue_init(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).map_err(|e| e.to_string())?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| e.to_string())?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| e.to_string())?;

    let layout = layout(sources.monitors, sources.all.len());
    let height = (HEADER_H + layout.content_h + FOOTER_H).min(MAX_DIALOG_H);
    let size = (
        scale_logical_u32(DIALOG_W as u32),
        scale_logical_u32(height as u32),
    );
    let pool =
        SlotPool::new((size.0 * size.1 * 4 * 2) as usize, &shm).map_err(|e| e.to_string())?;

    let surface = compositor.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("vexel-share-picker"),
        None,
    );
    layer.set_size(size.0, size.1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(crate::FALLBACK_THEME_TOML).expect("valid embedded theme")
    });
    let previews = previews(&sources, dir, &conn, &qh);
    let icons = load_icons(&sources, &theme);
    let mut app = PickApp {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        layer,
        pool,
        scale,
        size,
        height,
        configured: false,
        dirty: true,
        done: None,
        theme,
        sources,
        icons,
        layout,
        scroll: 0.0,
        wheel: ScrollAccumulator::default(),
        // Nothing yet: Enter alone must not share anything.
        selected: None,
        hovered: None,
        last_click: None,
        text: TextEngine::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
    };
    let choice = loop {
        if let Some(choice) = app.done {
            break choice;
        }
        for (index, picture) in previews.try_iter() {
            app.sources.all[index].picture = Some(picture);
            app.dirty = true;
        }
        if app.dirty && app.configured {
            app.render();
        }
        queue
            .blocking_dispatch(&mut app)
            .map_err(|e| e.to_string())?;
    };
    if let Some(source) = choice.and_then(|i| app.sources.all.get(i)) {
        println!("{}", source.answer);
    }
    Ok(())
}

fn load_icons(sources: &Sources, theme: &Theme) -> Vec<Option<IconPixmap>> {
    let mut loader = IconLoader::new();
    loader.set_preferred_theme(Some(theme.effective_icon_theme(theme.meta.appearance)));
    let dark = theme.meta.appearance == Appearance::Dark;
    let ink = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
    sources
        .all
        .iter()
        .map(|source| {
            // A monitor does well without, it says so in the heading.
            let name = vexel_ui::app_icon_name(source.app_id.as_ref()?)?;
            loader.load(&name, None, dark, false, 96, ink).or_else(|| {
                let fallback = "application-x-executable";
                loader.load(fallback, None, dark, false, 96, ink)
            })
        })
        .collect()
}

impl KeyboardHandler for PickApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        match event.keysym {
            Keysym::Escape => self.done = Some(None),
            Keysym::Return | Keysym::KP_Enter => {
                if self.selected.is_some() {
                    self.done = Some(self.selected);
                }
            }
            key => {
                let key = match key {
                    Keysym::Tab => Keysym::Right,
                    Keysym::ISO_Left_Tab => Keysym::Left,
                    key => key,
                };
                let arrow = matches!(
                    key,
                    Keysym::Left
                        | Keysym::Right
                        | Keysym::Up
                        | Keysym::Down
                        | Keysym::Home
                        | Keysym::End
                );
                if arrow {
                    if let Some(to) = neighbour(&self.layout.cards, self.selected, key) {
                        self.select(to);
                    }
                }
            }
        }
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: u32,
    ) {
    }
}

impl PointerHandler for PickApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let x = ev.position.0 as f32 / UI_LAYOUT_SCALE;
            let y = ev.position.1 as f32 / UI_LAYOUT_SCALE;
            let hovered = match ev.kind {
                PointerEventKind::Leave { .. } => None,
                PointerEventKind::Press { button, time, .. } if button == BTN_LEFT => {
                    let hit = self.hit(x, y);
                    match hit {
                        Some(Hit::Cancel) => self.done = Some(None),
                        Some(Hit::Share) if self.selected.is_some() => {
                            self.done = Some(self.selected);
                        }
                        Some(Hit::Card(i)) => {
                            let double = self
                                .last_click
                                .is_some_and(|(last, at)| last == i && time.wrapping_sub(at) < 400);
                            if double {
                                self.done = Some(Some(i));
                            }
                            self.last_click = Some((i, time));
                            self.select(i);
                        }
                        _ => {}
                    }
                    hit
                }
                PointerEventKind::Axis {
                    vertical, source, ..
                } => {
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    let by = self.wheel.pixels(axis, 72.0) as f32;
                    self.scroll_to(self.scroll + by);
                    self.hit(x, y)
                }
                _ => self.hit(x, y),
            };
            if hovered != self.hovered {
                self.hovered = hovered;
                self.dirty = true;
            }
        }
    }
}

impl LayerShellHandler for PickApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.done = Some(None);
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        _: LayerSurfaceConfigure,
        _: u32,
    ) {
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for PickApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for PickApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        factor: i32,
    ) {
        self.dirty |= self.scale.set_integer_scale(factor);
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for PickApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for PickApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl vexel_ui::FractionalScaleHandler for PickApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}

impl ProvidesRegistryState for PickApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(PickApp);
delegate_output!(PickApp);
delegate_shm!(PickApp);
delegate_seat!(PickApp);
delegate_keyboard!(PickApp);
delegate_pointer!(PickApp);
delegate_layer!(PickApp);
delegate_registry!(PickApp);
vexel_ui::delegate_fractional_scale!(PickApp);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_walk_the_cards_across_both_sections() {
        // Two monitors, five windows: rows of 2, 3 and 2 cards.
        let cards = layout(2, 7).cards;
        let go = |from, key| neighbour(&cards, Some(from), key).unwrap();
        assert_eq!(neighbour(&cards, None, Keysym::Down), Some(0));
        assert_eq!(neighbour(&cards, None, Keysym::End), Some(6));
        assert_eq!(go(0, Keysym::Down), 2);
        assert_eq!(go(1, Keysym::Down), 3);
        // Nothing below the third column of the middle row: the nearest card.
        assert_eq!(go(4, Keysym::Down), 6);
        assert_eq!(go(4, Keysym::Up), 1);
        assert_eq!(go(5, Keysym::Down), 5);
        assert_eq!(go(0, Keysym::Up), 0);
        assert_eq!(go(0, Keysym::Left), 0);
        assert_eq!(go(1, Keysym::Right), 2);
        assert_eq!(go(6, Keysym::Right), 6);
        assert_eq!(neighbour(&[], None, Keysym::Down), None);
    }

    #[test]
    fn cards_stay_inside_the_dialog() {
        let l = layout(1, 5);
        assert_eq!(l.sections.len(), 2);
        assert!(l.cards.iter().all(|c| c.x + c.w <= DIALOG_W - PAD + 0.01));
        assert!(l.cards.iter().all(|c| c.y + c.h <= l.content_h));
        // Without windows there is no empty heading.
        assert_eq!(layout(1, 1).sections.len(), 1);
    }

    #[test]
    fn answers_are_what_the_portal_expects() {
        let mut window: WindowInfo = serde_json::from_value(serde_json::json!({
            "id": 7, "app_id": "firefox", "title": " ", "output": "DP-1", "desktop": 1,
            "focused": false, "minimized": false, "snap": null, "toplevel_id": "ab12"
        }))
        .unwrap();
        let source = window_source(&window).unwrap();
        assert_eq!(source.answer, "Window: ab12");
        assert_eq!(source.label, "firefox");
        assert_eq!(source.preview_id, Some(7));
        window.minimized = true;
        let minimized = window_source(&window).unwrap();
        assert_eq!(minimized.answer, source.answer);
        assert!(minimized.preview_id.is_none());
        window.toplevel_id.clear();
        assert!(window_source(&window).is_none());
    }
}
