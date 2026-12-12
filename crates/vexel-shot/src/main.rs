mod capture;

use std::os::fd::AsRawFd;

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
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use vexel_protocol::Theme;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::capture::{
    copy_png_to_clipboard, default_screenshot_path, encode_cropped_png, focused_window_selection,
    query_wm_theme, query_wm_windows, render_annotations, request_wm_capture, save_png_file,
    spawn_via_wm, Annotation, CapturedFrame, ToolKind,
};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/slate-carbon.toml");

const PALETTE: [Color; 5] = [
    Color { r: 239, g: 68, b: 68, a: 255 },   // Red
    Color { r: 250, g: 204, b: 21, a: 255 },  // Yellow
    Color { r: 34, g: 197, b: 94, a: 255 },   // Green
    Color { r: 59, g: 130, b: 246, a: 255 },  // Blue
    Color { r: 255, g: 255, b: 255, a: 255 }, // White
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShotHit {
    Tool(ToolKind),
    Color(usize),
    Undo,
    WindowCapture,
    FullScreen,
    DelayedRecapture,
    Copy,
    Save,
    OpenViewer,
    Cancel,
}

struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hit: ShotHit,
}

struct ShotApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    layer_shell: LayerShell,

    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    frame: CapturedFrame,
    /// Selection rectangle in `frame` pixel coordinates `(x0, y0, x1, y1)`.
    selection: Option<(f32, f32, f32, f32)>,
    tool: ToolKind,
    color_idx: usize,
    annotations: Vec<Annotation>,
    active_draw: Option<Annotation>,
    dragging_selection: bool,

    cursor_phys: (f32, f32),
    hovered: Option<ShotHit>,
    hits: Vec<HitRect>,
    modifiers: Modifiers,

    text_engine: TextEngine,
    canvas: Option<Canvas>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

impl ShotApp {
    fn phys_to_frame(&self, px: f32, py: f32) -> (f32, f32) {
        let pw = (self.width * BUF_SCALE).max(1) as f32;
        let ph = (self.height * BUF_SCALE).max(1) as f32;
        let fx = (px / pw * self.frame.width as f32).clamp(0.0, self.frame.width as f32);
        let fy = (py / ph * self.frame.height as f32).clamp(0.0, self.frame.height as f32);
        (fx, fy)
    }

    fn normalized_selection(&self) -> (u32, u32, u32, u32) {
        if let Some((x0, y0, x1, y1)) = self.selection {
            let rx = x0.min(x1).max(0.0).round() as u32;
            let ry = y0.min(y1).max(0.0).round() as u32;
            let rw = (x1 - x0).abs().round().max(1.0) as u32;
            let rh = (y1 - y0).abs().round().max(1.0) as u32;
            if rw >= 4 && rh >= 4 {
                return (rx, ry, rw, rh);
            }
        }
        (0, 0, self.frame.width, self.frame.height)
    }

    fn finish_capture(&mut self, copy: bool, save: bool, open_viewer: bool) {
        let (x, y, w, h) = self.normalized_selection();
        let Ok(png) = encode_cropped_png(&self.frame, x, y, w, h, &self.annotations) else {
            error!("failed to encode screenshot PNG");
            self.exit = true;
            return;
        };

        let mut saved_path = None;
        if save || open_viewer {
            let p = default_screenshot_path();
            if let Err(err) = save_png_file(&p, &png) {
                error!(error = %err, "failed to save screenshot");
            } else {
                info!(path = %p.display(), width = w, height = h, "saved screenshot PNG");
                saved_path = Some(p);
            }
        }
        if copy {
            let ok = copy_png_to_clipboard(&png);
            info!(clipboard_ok = ok, width = w, height = h, "copied screenshot to clipboard");
            if !ok && saved_path.is_none() {
                // Fallback: save file if wl-copy isn't installed so the shot is never lost!
                let p = default_screenshot_path();
                let _ = save_png_file(&p, &png);
                saved_path = Some(p);
            }
        }
        if open_viewer {
            if let Some(p) = saved_path {
                spawn_via_wm(&format!("vexel-view {}", p.display()));
            }
        }
        self.exit = true;
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<ShotHit> {
        for h in self.hits.iter().rev() {
            if px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h {
                return Some(h.hit);
            }
        }
        None
    }

    fn render(&mut self) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }
        self.hits.clear();

        let phys_w = self.width * BUF_SCALE;
        let phys_h = self.height * BUF_SCALE;
        let s = BUF_SCALE as f32;
        let w = phys_w as f32;
        let h = phys_h as f32;

        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(phys_w, phys_h);
        }
        let Some(canvas) = self.canvas.as_mut() else {
            return;
        };

        let c_surface =
            Color::from_hex_or(&self.theme.colors.surface, Color::rgba(25, 29, 39, 245));
        let c_border =
            Color::from_hex_or(&self.theme.colors.border, Color::rgba(58, 65, 82, 255));
        let c_accent =
            Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text =
            Color::from_hex_or(&self.theme.colors.text_primary, Color::rgba(238, 242, 248, 255));
        let c_ok = Color::from_hex_or(&self.theme.colors.ok, Color::rgba(82, 206, 142, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());

        // 1. Draw the frozen screenshot fullscreen
        canvas.draw_rgba_scaled(
            &self.frame.rgba,
            self.frame.width,
            self.frame.height,
            0,
            0,
            phys_w as i32,
            phys_h as i32,
        );

        let sx = w / self.frame.width.max(1) as f32;
        let sy = h / self.frame.height.max(1) as f32;

        // 2. Render committed + in-progress annotations
        render_annotations(canvas, &self.annotations, 0.0, 0.0, sx, sy);
        if let Some(ref cur) = self.active_draw {
            render_annotations(canvas, std::slice::from_ref(cur), 0.0, 0.0, sx, sy);
        }

        // 3. Dim everything outside the selection rectangle
        let dim = Color::rgba(8, 10, 15, 128);
        if let Some((fx0, fy0, fx1, fy1)) = self.selection {
            let x0 = (fx0.min(fx1) * sx).round() as i32;
            let y0 = (fy0.min(fy1) * sy).round() as i32;
            let x1 = (fx0.max(fx1) * sx).round() as i32;
            let y1 = (fy0.max(fy1) * sy).round() as i32;
            let rw = (x1 - x0).max(1);
            let rh = (y1 - y0).max(1);

            canvas.fill_rect_fast(0, 0, phys_w as i32, y0, dim);
            canvas.fill_rect_fast(0, y1, phys_w as i32, phys_h as i32 - y1, dim);
            canvas.fill_rect_fast(0, y0, x0, rh, dim);
            canvas.fill_rect_fast(x1, y0, phys_w as i32 - x1, rh, dim);

            // Crisp selection frame
            canvas.stroke_rounded_rect(
                x0 as f32,
                y0 as f32,
                rw as f32,
                rh as f32,
                1.0,
                (2.0 * s).max(2.0),
                c_accent,
            );

            // Dimension badge above selection
            let dim_lbl = format!(
                "{} × {} px",
                (fx1 - fx0).abs().round() as u32,
                (fy1 - fy0).abs().round() as u32
            );
            let bw = 112.0 * s;
            let bh = 24.0 * s;
            let bx = (x0 as f32).clamp(8.0 * s, w - bw - 8.0 * s);
            let by = if y0 as f32 > bh + 10.0 * s {
                y0 as f32 - bh - 6.0 * s
            } else {
                y0 as f32 + 6.0 * s
            };
            canvas.fill_rounded_rect(bx, by, bw, bh, 5.0 * s, c_surface);
            self.text_engine.draw_text(
                canvas,
                &dim_lbl,
                bx as i32,
                by as i32,
                bw as i32,
                bh as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Center,
                },
            );
        } else {
            canvas.fill_rect_fast(0, 0, phys_w as i32, phys_h as i32, dim);
            // Crosshair guide lines
            let cx = self.cursor_phys.0.round() as i32;
            let cy = self.cursor_phys.1.round() as i32;
            let guide = Color::rgba(255, 255, 255, 90);
            canvas.fill_rect_fast(cx, 0, 1, phys_h as i32, guide);
            canvas.fill_rect_fast(0, cy, phys_w as i32, 1, guide);
        }

        // 4. Floating Snipping Toolbar (top-center)
        let tb_h = 40.0 * s;
        let tb_w = (920.0 * s).min(w - 24.0 * s);
        let tb_x = (w - tb_w) * 0.5;
        let tb_y = 14.0 * s;

        canvas.fill_rounded_rect(tb_x, tb_y, tb_w, tb_h, 10.0 * s, c_surface.with_alpha(244));
        canvas.stroke_rounded_rect(tb_x, tb_y, tb_w, tb_h, 10.0 * s, 1.0, c_border);

        let mut tx = tb_x + 8.0 * s;
        let by = tb_y + 6.0 * s;
        let bh = 28.0 * s;

        let tools = [
            (ToolKind::Select, vexel_i18n::t("shot.tool_select")),
            (ToolKind::Rect, vexel_i18n::t("shot.tool_rect")),
            (ToolKind::Arrow, vexel_i18n::t("shot.tool_arrow")),
            (ToolKind::Highlight, vexel_i18n::t("shot.tool_highlight")),
            (ToolKind::Freehand, vexel_i18n::t("shot.tool_freehand")),
            (ToolKind::Blur, vexel_i18n::t("shot.tool_blur")),
        ];
        for (kind, lbl) in tools {
            let bw = 58.0 * s;
            let active = self.tool == kind;
            let hit = ShotHit::Tool(kind);
            let hov = self.hovered == Some(hit);
            canvas.fill_rounded_rect(
                tx,
                by,
                bw,
                bh,
                6.0 * s,
                if active {
                    c_accent
                } else if hov {
                    c_accent.with_alpha(64)
                } else {
                    Color::rgba(0, 0, 0, 48)
                },
            );
            self.text_engine.draw_text(
                canvas,
                &lbl,
                tx as i32,
                by as i32,
                bw as i32,
                bh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    bold: active,
                    color: if active { c_accent_txt } else { c_text },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            self.hits.push(HitRect { x: tx, y: by, w: bw, h: bh, hit });
            tx += bw + 4.0 * s;
        }

        tx += 4.0 * s;
        // Color swatches
        for (ci, &col) in PALETTE.iter().enumerate() {
            let d = 18.0 * s;
            let cy = tb_y + (tb_h - d) * 0.5;
            let sel = ci == self.color_idx;
            canvas.fill_rounded_rect(tx, cy, d, d, d * 0.5, col);
            if sel {
                canvas.stroke_rounded_rect(
                    tx - 2.0 * s,
                    cy - 2.0 * s,
                    d + 4.0 * s,
                    d + 4.0 * s,
                    (d + 4.0 * s) * 0.5,
                    (1.5 * s).max(1.0),
                    c_text,
                );
            }
            self.hits.push(HitRect {
                x: tx - 2.0 * s,
                y: cy - 2.0 * s,
                w: d + 4.0 * s,
                h: d + 4.0 * s,
                hit: ShotHit::Color(ci),
            });
            tx += d + 6.0 * s;
        }

        // Right-aligned action buttons
        let actions = [
            (ShotHit::Cancel, "Esc".to_string(), 38.0 * s, Color::rgba(0, 0, 0, 60), c_text),
            (ShotHit::OpenViewer, "View".to_string(), 46.0 * s, Color::rgba(0, 0, 0, 60), c_text),
            (ShotHit::Save, vexel_i18n::t("shot.btn_save"), 70.0 * s, c_ok.with_alpha(215), Color::rgba(12, 16, 22, 255)),
            (ShotHit::Copy, vexel_i18n::t("shot.btn_copy"), 66.0 * s, c_accent, c_accent_txt),
            (ShotHit::DelayedRecapture, "3s".to_string(), 32.0 * s, Color::rgba(0, 0, 0, 60), c_text),
            (ShotHit::WindowCapture, vexel_i18n::t("shot.btn_window"), 54.0 * s, Color::rgba(0, 0, 0, 60), c_text),
            (ShotHit::FullScreen, vexel_i18n::t("shot.btn_full"), 38.0 * s, Color::rgba(0, 0, 0, 60), c_text),
            (ShotHit::Undo, vexel_i18n::t("shot.btn_undo"), 42.0 * s, Color::rgba(0, 0, 0, 60), c_text),
        ];
        let mut rx = tb_x + tb_w - 8.0 * s;
        for (hit, lbl, bw, bg, fg) in actions {
            rx -= bw;
            if rx < tx + 4.0 * s {
                break;
            }
            let hov = self.hovered == Some(hit);
            let draw_bg = if hov { c_accent } else { bg };
            canvas.fill_rounded_rect(rx, by, bw, bh, 6.0 * s, draw_bg);
            self.text_engine.draw_text(
                canvas,
                &lbl,
                rx as i32,
                by as i32,
                bw as i32,
                bh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    bold: matches!(hit, ShotHit::Copy | ShotHit::Save),
                    color: if hov { c_accent_txt } else { fg },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            self.hits.push(HitRect { x: rx, y: by, w: bw, h: bh, hit });
            rx -= 4.0 * s;
        }

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = self.layer.wl_surface();
            wl_surf.set_buffer_scale(BUF_SCALE as i32);
            let _ = buffer.attach_to(wl_surf);
            wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            wl_surf.commit();
        }
        self.dirty = false;
    }
}

impl CompositorHandler for ShotApp {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {
        self.dirty = true;
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for ShotApp {
    fn output_state(&mut self) -> &mut OutputState { &mut self.output_state }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for ShotApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        if configure.new_size.0 > 0 {
            self.width = configure.new_size.0;
        }
        if configure.new_size.1 > 0 {
            self.height = configure.new_size.1;
        }
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for ShotApp {
    fn seat_state(&mut self) -> &mut SeatState { &mut self.seat_state }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() { kb.release(); }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() { ptr.release(); }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for ShotApp {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        match event.keysym {
            Keysym::Escape => self.exit = true,
            Keysym::Return | Keysym::KP_Enter => self.finish_capture(true, shift, false),
            Keysym::c | Keysym::C if ctrl => self.finish_capture(true, false, false),
            Keysym::s | Keysym::S if ctrl => self.finish_capture(false, true, false),
            Keysym::z | Keysym::Z if ctrl => {
                if self.annotations.pop().is_some() {
                    self.dirty = true;
                }
            }
            Keysym::f | Keysym::F => {
                self.selection = Some((0.0, 0.0, self.frame.width as f32, self.frame.height as f32));
                self.dirty = true;
            }
            Keysym::v | Keysym::V => {
                self.tool = ToolKind::Select;
                self.dirty = true;
            }
            Keysym::r | Keysym::R => {
                self.tool = ToolKind::Rect;
                self.dirty = true;
            }
            Keysym::a | Keysym::A => {
                self.tool = ToolKind::Arrow;
                self.dirty = true;
            }
            Keysym::h | Keysym::H => {
                self.tool = ToolKind::Highlight;
                self.dirty = true;
            }
            Keysym::p | Keysym::P => {
                self.tool = ToolKind::Freehand;
                self.dirty = true;
            }
            Keysym::b | Keysym::B => {
                self.tool = ToolKind::Blur;
                self.dirty = true;
            }
            Keysym::w | Keysym::W => {
                let wins = query_wm_windows();
                self.selection = Some(focused_window_selection(
                    self.frame.width,
                    self.frame.height,
                    &wins,
                ));
                self.dirty = true;
            }
            Keysym::o | Keysym::O => self.finish_capture(false, true, true),
            _ => {}
        }
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for ShotApp {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            let px = (ev.position.0 * BUF_SCALE as f64) as f32;
            let py = (ev.position.1 * BUF_SCALE as f64) as f32;
            self.cursor_phys = (px, py);

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.dragging_selection {
                        let (fx, fy) = self.phys_to_frame(px, py);
                        if let Some((x0, y0, _, _)) = self.selection {
                            self.selection = Some((x0, y0, fx, fy));
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self.active_draw.is_some() {
                        let (fx, fy) = self.phys_to_frame(px, py);
                        if let Some(ref mut ann) = self.active_draw {
                            match ann {
                                Annotation::Rect { x1, y1, .. }
                                | Annotation::Arrow { x1, y1, .. }
                                | Annotation::Highlight { x1, y1, .. }
                                | Annotation::Blur { x1, y1, .. } => {
                                    *x1 = fx;
                                    *y1 = fy;
                                }
                                Annotation::Freehand { points, .. } => {
                                    points.push((fx, fy));
                                }
                            }
                        }
                        self.dirty = true;
                        continue;
                    }
                    let h = self.hit_test(px, py);
                    if h != self.hovered || self.selection.is_none() {
                        self.hovered = h;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if let Some(hit) = self.hit_test(px, py) {
                        match hit {
                            ShotHit::Tool(t) => {
                                self.tool = t;
                                self.dirty = true;
                            }
                            ShotHit::Color(ci) => {
                                self.color_idx = ci;
                                self.dirty = true;
                            }
                            ShotHit::Undo => {
                                if self.annotations.pop().is_some() {
                                    self.dirty = true;
                                }
                            }
                            ShotHit::FullScreen => {
                                self.selection = Some((
                                    0.0,
                                    0.0,
                                    self.frame.width as f32,
                                    self.frame.height as f32,
                                ));
                                self.dirty = true;
                            }
                            ShotHit::WindowCapture => {
                                let wins = query_wm_windows();
                                self.selection = Some(focused_window_selection(
                                    self.frame.width,
                                    self.frame.height,
                                    &wins,
                                ));
                                self.dirty = true;
                            }
                            ShotHit::DelayedRecapture => {
                                spawn_via_wm("vexel-shot --delay 3");
                                self.exit = true;
                            }
                            ShotHit::Copy => self.finish_capture(true, false, false),
                            ShotHit::Save => self.finish_capture(false, true, false),
                            ShotHit::OpenViewer => self.finish_capture(false, true, true),
                            ShotHit::Cancel => self.exit = true,
                        }
                        continue;
                    }
                    let (fx, fy) = self.phys_to_frame(px, py);
                    let col = PALETTE[self.color_idx];
                    match self.tool {
                        ToolKind::Select => {
                            self.selection = Some((fx, fy, fx, fy));
                            self.dragging_selection = true;
                            self.dirty = true;
                        }
                        ToolKind::Rect => {
                            self.active_draw = Some(Annotation::Rect { x0: fx, y0: fy, x1: fx, y1: fy, color: col });
                        }
                        ToolKind::Arrow => {
                            self.active_draw = Some(Annotation::Arrow { x0: fx, y0: fy, x1: fx, y1: fy, color: col });
                        }
                        ToolKind::Highlight => {
                            self.active_draw = Some(Annotation::Highlight { x0: fx, y0: fy, x1: fx, y1: fy, color: col });
                        }
                        ToolKind::Freehand => {
                            self.active_draw = Some(Annotation::Freehand { points: vec![(fx, fy)], color: col });
                        }
                        ToolKind::Blur => {
                            self.active_draw = Some(Annotation::Blur {
                                x0: fx,
                                y0: fy,
                                x1: fx,
                                y1: fy,
                                block_size: 14,
                            });
                        }
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.dragging_selection = false;
                    if let Some(ann) = self.active_draw.take() {
                        self.annotations.push(ann);
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for ShotApp {
    fn shm_state(&mut self) -> &mut Shm { &mut self.shm }
}

delegate_compositor!(ShotApp);
delegate_output!(ShotApp);
delegate_shm!(ShotApp);
delegate_seat!(ShotApp);
delegate_keyboard!(ShotApp);
delegate_pointer!(ShotApp);
delegate_layer!(ShotApp);
delegate_registry!(ShotApp);

impl ProvidesRegistryState for ShotApp {
    fn registry(&mut self) -> &mut RegistryState { &mut self.registry_state }
    registry_handlers![OutputState, SeatState];
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let full_only = args.iter().any(|a| a == "--full");
    let mut delay_secs: u64 = 0;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--delay" {
            if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) {
                delay_secs = v.min(60);
            }
            i += 2;
        } else if let Some(rest) = args[i].strip_prefix("--delay=") {
            if let Ok(v) = rest.parse::<u64>() {
                delay_secs = v.min(60);
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    if delay_secs > 0 {
        info!(delay_secs, "waiting before capturing screenshot");
        std::thread::sleep(std::time::Duration::from_secs(delay_secs));
    }

    let frame = match request_wm_capture() {
        Ok(f) => f,
        Err(err) => {
            error!("Screenshot capture failed: {err}");
            std::process::exit(1);
        }
    };

    if full_only {
        match encode_cropped_png(&frame, 0, 0, frame.width, frame.height, &[]) {
            Ok(png) => {
                let p = default_screenshot_path();
                let _ = save_png_file(&p, &png);
                let _ = copy_png_to_clipboard(&png);
                info!(path = %p.display(), "saved fullscreen screenshot");
            }
            Err(err) => error!("{err}"),
        }
        return;
    }

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to connect to Wayland display: {e}");
            std::process::exit(1);
        }
    };

    let (globals, mut event_queue) =
        registry_queue_init(&conn).expect("failed to init wayland registry");
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");
    let pool = SlotPool::new(1920 * 1080 * 4 * 2, &shm).expect("failed to create shm pool");

    let wl_surface = compositor_state.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        wl_surface,
        Layer::Overlay,
        Some("vexel-shot"),
        None,
    );
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.set_size(0, 0);
    layer.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });

    let mut app = ShotApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        layer_shell,

        layer,
        pool,
        width: 1280,
        height: 720,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        frame,
        selection: None,
        tool: ToolKind::Select,
        color_idx: 0,
        annotations: Vec::new(),
        active_draw: None,
        dragging_selection: false,

        cursor_phys: (0.0, 0.0),
        hovered: None,
        hits: Vec::with_capacity(32),
        modifiers: Modifiers::default(),

        text_engine: TextEngine::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
    };

    info!("vexel-shot snipping overlay active");

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }
        if app.dirty && app.configured {
            app.render();
        }
        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pfd, 1, 60) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}
