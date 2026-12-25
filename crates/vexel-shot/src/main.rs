mod capture;
mod pick;

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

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
use vexel_protocol::{app_config_display_path, ShotAppConfig, Theme};
use vexel_ui::{
    send_desktop_notification_and_wait, ui_layout_scale, Canvas, Color, SettingRow,
    SettingsModalHit, SettingsModalState, TextAlign, TextEngine, TextStyle,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::capture::{
    annotation_bounds, copy_png_to_clipboard, copy_text_to_clipboard, default_screenshot_path_in,
    encode_cropped_png, open_in_viewer, query_wm_outputs, query_wm_theme, render_annotations,
    request_wm_capture, run_ocr_on_png, save_png_file, spawn_via_wm, start_region_recording,
    stop_active_recording, Annotation, CapturedFrame, ToolKind,
};

const BTN_LEFT: u32 = 0x110;
/// Shade laid over everything outside the selection.
const DIM_COLOR: Color = Color::rgba(8, 10, 15, 128);
const BTN_RIGHT: u32 = 0x111;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelDragMode {
    New,
    Move {
        off_x: i32,
        off_y: i32,
        w: i32,
        h: i32,
    },
    Resize {
        left: bool,
        right: bool,
        top: bool,
        bottom: bool,
    },
}
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");

const PALETTE: [Color; 5] = [
    Color {
        r: 239,
        g: 68,
        b: 68,
        a: 255,
    }, // Red
    Color {
        r: 250,
        g: 204,
        b: 21,
        a: 255,
    }, // Yellow
    Color {
        r: 34,
        g: 197,
        b: 94,
        a: 255,
    }, // Green
    Color {
        r: 59,
        g: 130,
        b: 246,
        a: 255,
    }, // Blue
    Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    }, // White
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
    Ocr,
    Record,
    OpenViewer,
    Cancel,
}

/// What to produce after the overlay has been taken off the screen.
#[derive(Debug, Clone, Copy)]
enum FinishAction {
    Capture {
        copy: bool,
        save: bool,
        open_viewer: bool,
    },
    Ocr,
    Record,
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
    surface: wl_surface::WlSurface,
    target: Option<wl_output::WlOutput>,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    app_cfg: ShotAppConfig,
    settings_modal: SettingsModalState,
    frame: CapturedFrame,
    /// Selection rectangle in `frame` pixel coordinates `(x0, y0, x1, y1)`.
    selection: Option<(f32, f32, f32, f32)>,
    tool: ToolKind,
    color_idx: usize,
    annotations: Vec<Annotation>,
    redo_stack: Vec<Annotation>,
    active_draw: Option<Annotation>,
    sel_drag: Option<SelDragMode>,

    cursor_phys: (f32, f32),
    hovered: Option<ShotHit>,
    hits: Vec<HitRect>,
    modifiers: Modifiers,

    text_engine: TextEngine,
    canvas: Option<Canvas>,
    /// The screenshot scaled to the surface once per size: undo rebuilds from it without rescaling.
    base_scaled: Option<Canvas>,
    /// Pre-scaled screenshot + committed annotations (rebuilt only on resize or annotation change).
    base_bright: Option<Canvas>,
    /// Pre-dimmed copy of `base_bright` for instant selection dragging.
    base_dimmed: Option<Canvas>,
    base_dirty: bool,
    /// The last entry of `annotations` was just committed: paint it into the bases in place
    /// instead of rebuilding them.
    base_append: bool,
    /// Persistent ARGB8888 backing buffer updated incrementally in dirty rects.
    shm_argb: Vec<u8>,
    shm_full_dirty: bool,
    prev_sel_box: Option<(i32, i32, i32, i32)>,
    prev_badge_box: Option<(i32, i32, i32, i32)>,
    prev_crosshair: Option<(i32, i32)>,
    prev_toolbar_box: Option<(i32, i32, i32, i32)>,
    /// Area the in-progress annotation painted last frame.
    prev_ann_box: Option<(i32, i32, i32, i32)>,
    /// Selection in canvas pixels as of the last frame.
    prev_sel_rect: Option<(i32, i32, i32, i32)>,
    frame_pending: bool,
    last_commit: Instant,
    finish: Option<FinishAction>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

impl ShotApp {
    fn phys_to_frame(&self, px: f32, py: f32) -> (f32, f32) {
        let (pw, ph) = self.scale.buffer_size(self.width, self.height);
        let (pw, ph) = (pw as f32, ph as f32);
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

    fn build_settings_rows(app_cfg: &ShotAppConfig) -> Vec<SettingRow> {
        vec![
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_behavior"),
            },
            SettingRow::Choice {
                id: 1,
                label: vexel_i18n::t("ux.shot_set_delay"),
                desc: None,
                options: vec![
                    ("1".into(), "1s".into()),
                    ("3".into(), "3s".into()),
                    ("5".into(), "5s".into()),
                    ("10".into(), "10s".into()),
                ],
                selected: app_cfg.delay_secs.to_string(),
            },
            SettingRow::Toggle {
                id: 2,
                label: vexel_i18n::t("ux.shot_set_copy_after_save"),
                desc: None,
                value: app_cfg.copy_after_save,
            },
        ]
    }

    fn handle_settings_action(&mut self, action: SettingsModalHit) {
        match action {
            SettingsModalHit::Close => {
                self.settings_modal.close();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            SettingsModalHit::Reset => {
                self.app_cfg = ShotAppConfig::default();
                self.color_idx = self.app_cfg.default_color.min(PALETTE.len() - 1);
                let _ = self.app_cfg.save();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            SettingsModalHit::Choice(1, val) => {
                if let Ok(d) = val.parse::<u64>() {
                    self.app_cfg.delay_secs = d.clamp(1, 30);
                    let _ = self.app_cfg.save();
                    self.shm_full_dirty = true;
                    self.dirty = true;
                }
            }
            SettingsModalHit::Toggle(2) => {
                self.app_cfg.copy_after_save = !self.app_cfg.copy_after_save;
                let _ = self.app_cfg.save();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// Ends the overlay; the result is produced by [`Self::run_finish`] once it is hidden.
    fn finish_capture(&mut self, copy: bool, save: bool, open_viewer: bool) {
        self.finish = Some(FinishAction::Capture {
            copy,
            save,
            open_viewer,
        });
        self.exit = true;
    }

    fn finish_ocr(&mut self) {
        self.finish = Some(FinishAction::Ocr);
        self.exit = true;
    }

    fn finish_record(&mut self) {
        self.finish = Some(FinishAction::Record);
        self.exit = true;
    }

    fn run_finish(&mut self, action: FinishAction) {
        match action {
            FinishAction::Capture {
                copy,
                save,
                open_viewer,
            } => self.export_capture(copy, save, open_viewer),
            FinishAction::Ocr => self.export_ocr(),
            FinishAction::Record => self.start_recording_selection(),
        }
    }

    fn export_capture(&mut self, copy: bool, save: bool, open_viewer: bool) {
        let copy = copy || (save && self.app_cfg.copy_after_save);
        let (x, y, w, h) = self.normalized_selection();
        let png = match encode_cropped_png(&self.frame, x, y, w, h, &self.annotations) {
            Ok(png) => png,
            Err(err) => {
                error!(error = %err, "failed to encode screenshot PNG");
                send_desktop_notification_and_wait("VEXEL Shot", &err, "");
                return;
            }
        };

        let saved_path = export_png(
            &png,
            w,
            h,
            self.app_cfg.save_dir.as_deref(),
            copy,
            save || open_viewer,
            send_desktop_notification_and_wait,
        );
        if open_viewer {
            if let Some(p) = saved_path {
                open_in_viewer(&p);
            }
        }
    }

    fn export_ocr(&mut self) {
        let (x, y, w, h) = self.normalized_selection();
        let png = match encode_cropped_png(&self.frame, x, y, w, h, &[]) {
            Ok(png) => png,
            Err(error) => {
                send_desktop_notification_and_wait(&vexel_i18n::t("shot.ocr_title"), &error, "");
                return;
            }
        };
        match run_ocr_on_png(&png) {
            Ok(txt) if !txt.is_empty() => {
                let copied = copy_text_to_clipboard(&txt);
                let preview: String = txt
                    .lines()
                    .next()
                    .unwrap_or(&txt)
                    .chars()
                    .take(80)
                    .collect();
                send_desktop_notification_and_wait(
                    &vexel_i18n::t("shot.ocr_title"),
                    &vexel_i18n::t(if copied {
                        "shot.ocr_copied"
                    } else {
                        "ux.copy_failed"
                    }),
                    &preview,
                );
            }
            Ok(_) => {
                send_desktop_notification_and_wait(
                    &vexel_i18n::t("shot.ocr_title"),
                    &vexel_i18n::t("shot.ocr_empty"),
                    &format!("{w} × {h} px"),
                );
            }
            Err(err) => {
                send_desktop_notification_and_wait(&vexel_i18n::t("shot.ocr_title"), &err, "");
            }
        }
    }

    fn start_recording_selection(&mut self) {
        if !self.frame.recording_layout_unchanged(&query_wm_outputs()) {
            send_desktop_notification_and_wait(
                "VEXEL Shot",
                &vexel_i18n::t("shot.err_output_changed"),
                "",
            );
            return;
        }
        let (x, y, w, h) = self
            .frame
            .selection_to_global_logical(self.normalized_selection());
        match start_region_recording(x, y, w, h, self.app_cfg.save_dir.as_deref()) {
            Ok(path) => {
                info!(path = %path.display(), x, y, w, h, "started region screen recording");
                send_desktop_notification_and_wait(
                    "VEXEL Shot",
                    &vexel_i18n::t("shot.rec_started"),
                    &path.display().to_string(),
                );
            }
            Err(err) => {
                error!(error = %err, "failed to start screen recording");
                send_desktop_notification_and_wait("VEXEL Shot", &err, "");
            }
        }
    }

    fn hit_test_selection_handle(&self, fx: f32, fy: f32) -> Option<SelDragMode> {
        let (ax0, ay0, ax1, ay1) = self.selection?;
        let x0 = ax0.min(ax1);
        let y0 = ay0.min(ay1);
        let x1 = ax0.max(ax1);
        let y1 = ay0.max(ay1);
        if (x1 - x0) < 8.0 || (y1 - y0) < 8.0 {
            return None;
        }
        let tol = 14.0;
        let near_l = (fx - x0).abs() <= tol && fy >= y0 - tol && fy <= y1 + tol;
        let near_r = (fx - x1).abs() <= tol && fy >= y0 - tol && fy <= y1 + tol;
        let near_t = (fy - y0).abs() <= tol && fx >= x0 - tol && fx <= x1 + tol;
        let near_b = (fy - y1).abs() <= tol && fx >= x0 - tol && fx <= x1 + tol;
        if near_l || near_r || near_t || near_b {
            return Some(SelDragMode::Resize {
                left: near_l,
                right: near_r,
                top: near_t,
                bottom: near_b,
            });
        }
        if fx > x0 && fx < x1 && fy > y0 && fy < y1 {
            return Some(SelDragMode::Move {
                off_x: (fx - x0).round() as i32,
                off_y: (fy - y0).round() as i32,
                w: (x1 - x0).round() as i32,
                h: (y1 - y0).round() as i32,
            });
        }
        None
    }

    /// Selects the window in use; without one on this monitor the selection stays as it is.
    fn select_window(&mut self) {
        if let Some(sel) = self.frame.window_selection() {
            self.selection = Some(sel);
            self.dirty = true;
        }
    }

    fn nudge_selection(&mut self, dx: f32, dy: f32) {
        if let Some((ax0, ay0, ax1, ay1)) = self.selection {
            let x0 = ax0.min(ax1);
            let y0 = ay0.min(ay1);
            let w = (ax1 - ax0).abs();
            let h = (ay1 - ay0).abs();
            let fw = self.frame.width as f32;
            let fh = self.frame.height as f32;
            let nx0 = (x0 + dx).clamp(0.0, (fw - w).max(0.0));
            let ny0 = (y0 + dy).clamp(0.0, (fh - h).max(0.0));
            self.selection = Some((nx0, ny0, nx0 + w, ny0 + h));
            self.dirty = true;
        }
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<ShotHit> {
        for h in self.hits.iter().rev() {
            if px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h {
                return Some(h.hit);
            }
        }
        None
    }

    /// Brings the cached base layers up to date. Returns true when they were rebuilt as a
    /// whole, so the frame must be repainted in full.
    fn ensure_base_buffers(&mut self, phys_w: u32, phys_h: u32) -> bool {
        let size_changed = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if size_changed {
            let (Some(mut scaled), Some(bright), Some(dimmed), Some(canvas)) = (
                Canvas::new(phys_w, phys_h),
                Canvas::new(phys_w, phys_h),
                Canvas::new(phys_w, phys_h),
                Canvas::new(phys_w, phys_h),
            ) else {
                return false;
            };
            // Scale the frozen screenshot once per surface size, not per frame or annotation.
            scaled.draw_rgba_scaled(
                &self.frame.rgba,
                self.frame.width,
                self.frame.height,
                0,
                0,
                phys_w as i32,
                phys_h as i32,
            );
            self.base_scaled = Some(scaled);
            self.base_bright = Some(bright);
            self.base_dimmed = Some(dimmed);
            self.canvas = Some(canvas);
            self.shm_argb
                .resize((phys_w as usize) * (phys_h as usize) * 4, 0);
            self.base_dirty = true;
        }

        let sx = phys_w as f32 / self.frame.width.max(1) as f32;
        let sy = phys_h as f32 / self.frame.height.max(1) as f32;
        let (Some(scaled), Some(bright), Some(dimmed)) = (
            self.base_scaled.as_ref(),
            self.base_bright.as_mut(),
            self.base_dimmed.as_mut(),
        ) else {
            return false;
        };

        if self.base_dirty {
            bright.copy_from(scaled);
            render_annotations(bright, &self.annotations, 0.0, 0.0, sx, sy);
            dimmed.copy_from(bright);
            dimmed.fill_rect_fast(0, 0, phys_w as i32, phys_h as i32, DIM_COLOR);
            self.base_dirty = false;
            self.base_append = false;
            self.prev_sel_box = None;
            self.prev_badge_box = None;
            self.prev_crosshair = None;
            self.prev_toolbar_box = None;
            self.prev_ann_box = None;
            return true;
        }

        if self.base_append {
            self.base_append = false;
            if let Some(last) = self.annotations.last() {
                // Painting on top gives the same pixels as a rebuild: annotations are drawn in
                // order, and a pixelate area only reads what is already below it.
                render_annotations(bright, std::slice::from_ref(last), 0.0, 0.0, sx, sy);
                if let Some((x, y, w, h)) = annotation_bounds(last, 0.0, 0.0, sx, sy) {
                    dimmed.copy_rect_from(bright, x, y, w, h);
                    dimmed.fill_rect_fast(x, y, w, h, DIM_COLOR);
                    // The next frame restores this area from the updated bases.
                    self.prev_ann_box = union_rect(self.prev_ann_box, Some((x, y, w, h)));
                }
            }
        }
        false
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }
        self.hits.clear();

        let (phys_w, phys_h) = self.scale.buffer_size(self.width, self.height);
        let s = self.scale.factor() as f32;
        let w = phys_w as f32;
        let h = phys_h as f32;

        let rebuilt = self.ensure_base_buffers(phys_w, phys_h);
        let (Some(canvas), Some(base_bright), Some(base_dimmed)) = (
            self.canvas.as_mut(),
            self.base_bright.as_ref(),
            self.base_dimmed.as_ref(),
        ) else {
            return;
        };

        let c_surface =
            Color::from_hex_or(&self.theme.colors.surface, Color::rgba(25, 29, 39, 245));
        let c_border = Color::from_hex_or(&self.theme.colors.border, Color::rgba(58, 65, 82, 255));
        let c_accent =
            Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(
            &self.theme.colors.text_primary,
            Color::rgba(238, 242, 248, 255),
        );
        let c_ok = Color::from_hex_or(&self.theme.colors.ok, Color::rgba(82, 206, 142, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());

        let sx = w / self.frame.width.max(1) as f32;
        let sy = h / self.frame.height.max(1) as f32;

        let mut dirty_rects: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(12);
        // A full repaint also clears whatever the settings modal drew last frame.
        let full = rebuilt || self.shm_full_dirty || self.settings_modal.open;
        let mut full_swizzle = full;

        let sel_rect = self.selection.map(|(fx0, fy0, fx1, fy1)| {
            let x0 = (fx0.min(fx1) * sx).round() as i32;
            let y0 = (fy0.min(fy1) * sy).round() as i32;
            let x1 = (fx0.max(fx1) * sx).round() as i32;
            let y1 = (fy0.max(fy1) * sy).round() as i32;
            (x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
        });
        let sel_changed = full || sel_rect != self.prev_sel_rect;
        self.prev_sel_rect = sel_rect;
        let cur_ann_box = self
            .active_draw
            .as_ref()
            .and_then(|a| annotation_bounds(a, 0.0, 0.0, sx, sy));

        if full {
            canvas.copy_from(base_dimmed);
        } else {
            // Restore only what last frame's overlays covered, plus the in-progress
            // annotation's area: dimmed outside the selection, bright inside it.
            let mut restore: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(10);
            if sel_changed {
                restore.extend(self.prev_sel_box.take());
            } else if let Some(sel_box) = self.prev_sel_box {
                // Same selection: only its frame and handles get redrawn.
                restore.extend(frame_strips(sel_box, sel_rect));
            }
            restore.extend(self.prev_badge_box.take());
            if let Some((cx, cy)) = self.prev_crosshair.take() {
                restore.push((cx - 1, 0, 3, phys_h as i32));
                restore.push((0, cy - 1, phys_w as i32, 3));
            }
            restore.extend(self.prev_toolbar_box.take());
            restore.extend(self.prev_ann_box.take());
            restore.extend(cur_ann_box);
            for &(rx, ry, rw, rh) in &restore {
                canvas.copy_rect_from(base_dimmed, rx, ry, rw, rh);
                if let Some((ix, iy, iw, ih)) =
                    sel_rect.and_then(|s| intersect_rect((rx, ry, rw, rh), s))
                {
                    canvas.copy_rect_from(base_bright, ix, iy, iw, ih);
                }
                dirty_rects.push((rx, ry, rw, rh));
            }
        }
        self.prev_ann_box = cur_ann_box;

        // 2. Reveal bright selection rectangle via direct row memcpy + crisp 4-edge border
        if let (Some((fx0, fy0, fx1, fy1)), Some((x0, y0, rw, rh))) = (self.selection, sel_rect) {
            let x1 = x0 + rw;
            let y1 = y0 + rh;

            if sel_changed {
                canvas.copy_rect_from(base_bright, x0, y0, rw, rh);
            }

            if let Some(ref cur) = self.active_draw {
                render_annotations(canvas, std::slice::from_ref(cur), 0.0, 0.0, sx, sy);
            }

            // Crisp selection frame + 8 corner/edge resize handles
            let bt = (2.0 * s).round().max(2.0) as i32;
            canvas.fill_rect_fast(x0 - bt, y0 - bt, rw + bt * 2, bt, c_accent);
            canvas.fill_rect_fast(x0 - bt, y1, rw + bt * 2, bt, c_accent);
            canvas.fill_rect_fast(x0 - bt, y0, bt, rh, c_accent);
            canvas.fill_rect_fast(x1, y0, bt, rh, c_accent);

            let hs = (7.0 * s).round().max(6.0) as i32;
            let half = hs / 2;
            let mid_x = x0 + rw / 2;
            let mid_y = y0 + rh / 2;
            for (hx, hy) in [
                (x0, y0),
                (mid_x, y0),
                (x1, y0),
                (x0, mid_y),
                (x1, mid_y),
                (x0, y1),
                (mid_x, y1),
                (x1, y1),
            ] {
                canvas.fill_rect_fast(hx - half - 1, hy - half - 1, hs + 2, hs + 2, c_accent);
                canvas.fill_rect_fast(hx - half, hy - half, hs, hs, Color::WHITE);
            }

            let pad_h = half + bt + 2;
            let sel_box = (x0 - pad_h, y0 - pad_h, rw + pad_h * 2, rh + pad_h * 2);
            self.prev_sel_box = Some(sel_box);
            if sel_changed {
                dirty_rects.push(sel_box);
            }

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
            let badge_box = (
                bx.floor() as i32 - 2,
                by.floor() as i32 - 2,
                bw.ceil() as i32 + 4,
                bh.ceil() as i32 + 4,
            );
            self.prev_badge_box = Some(badge_box);
            dirty_rects.push(badge_box);
        } else {
            if let Some(ref cur) = self.active_draw {
                render_annotations(canvas, std::slice::from_ref(cur), 0.0, 0.0, sx, sy);
            }
            // Crosshair guide lines
            let cx = self.cursor_phys.0.round() as i32;
            let cy = self.cursor_phys.1.round() as i32;
            let guide = Color::rgba(255, 255, 255, 90);
            canvas.fill_rect_fast(cx, 0, 1, phys_h as i32, guide);
            canvas.fill_rect_fast(0, cy, phys_w as i32, 1, guide);
            self.prev_crosshair = Some((cx, cy));
            dirty_rects.push((cx - 1, 0, 3, phys_h as i32));
            dirty_rects.push((0, cy - 1, phys_w as i32, 3));
        }

        // 4. Floating Snipping Toolbar (adaptive: flips to bottom-center if selection overlaps top!)
        let tools = [
            (ToolKind::Select, vexel_i18n::t("shot.tool_select")),
            (ToolKind::Rect, vexel_i18n::t("shot.tool_rect")),
            (ToolKind::Arrow, vexel_i18n::t("shot.tool_arrow")),
            (ToolKind::Highlight, vexel_i18n::t("shot.tool_highlight")),
            (ToolKind::Freehand, vexel_i18n::t("shot.tool_freehand")),
            (ToolKind::Blur, vexel_i18n::t("shot.tool_blur")),
        ];
        // From right to left.
        let actions = [
            (
                ShotHit::Cancel,
                "Esc".to_string(),
                38.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
            (
                ShotHit::OpenViewer,
                vexel_i18n::t("shot.btn_view"),
                46.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
            (
                ShotHit::Record,
                vexel_i18n::t("shot.btn_record"),
                48.0,
                Color::rgba(220, 60, 72, 210),
                Color::rgba(255, 255, 255, 255),
            ),
            (
                ShotHit::Ocr,
                vexel_i18n::t("shot.btn_ocr"),
                44.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
            (
                ShotHit::Save,
                vexel_i18n::t("shot.btn_save"),
                70.0,
                c_ok.with_alpha(215),
                Color::rgba(12, 16, 22, 255),
            ),
            (
                ShotHit::Copy,
                vexel_i18n::t("shot.btn_copy"),
                66.0,
                c_accent,
                c_accent_txt,
            ),
            (
                ShotHit::DelayedRecapture,
                format!("{}s", self.app_cfg.delay_secs),
                34.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
            (
                ShotHit::WindowCapture,
                vexel_i18n::t("shot.btn_window"),
                54.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
            (
                ShotHit::FullScreen,
                vexel_i18n::t("shot.btn_full"),
                38.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
            (
                ShotHit::Undo,
                vexel_i18n::t("shot.btn_undo"),
                42.0,
                Color::rgba(0, 0, 0, 60),
                c_text,
            ),
        ];
        let label_style = |bold| TextStyle {
            font_family: ui_font,
            size: 11.0 * s,
            bold,
            ..Default::default()
        };
        let bold_action = |hit| matches!(hit, ShotHit::Copy | ShotHit::Save);
        let buttons: Vec<(f32, f32)> = tools
            .iter()
            // The active tool is bold: the buttons must not move when another one is picked.
            .map(|(_, lbl)| (58.0, lbl, true))
            .chain(
                actions
                    .iter()
                    .map(|(hit, lbl, bw, ..)| (*bw, lbl, bold_action(*hit))),
            )
            .map(|(bw, lbl, bold)| {
                let label_w = self.text_engine.measure_width(lbl, label_style(bold));
                (bw, label_w)
            })
            .collect();
        let (tb_w, button_widths) = toolbar_widths(&buttons, w - 24.0 * s, s);
        let (tool_widths, action_widths) = button_widths.split_at(tools.len());

        let tb_h = 40.0 * s;
        let tb_x = (w - tb_w) * 0.5;
        let top_overlapped = self
            .selection
            .map(|(_, fy0, _, fy1)| {
                fy0.min(fy1) * sy < tb_h + 26.0 * s && fy0.max(fy1) * sy < h - tb_h - 32.0 * s
            })
            .unwrap_or(false);
        let tb_y = if top_overlapped {
            h - tb_h - 14.0 * s
        } else {
            14.0 * s
        };
        let tb_box = (
            tb_x.floor() as i32 - 2,
            tb_y.floor() as i32 - 2,
            tb_w.ceil() as i32 + 4,
            tb_h.ceil() as i32 + 4,
        );
        self.prev_toolbar_box = Some(tb_box);
        dirty_rects.push(tb_box);

        canvas.fill_rounded_rect(tb_x, tb_y, tb_w, tb_h, 10.0 * s, c_surface.with_alpha(244));
        canvas.stroke_rounded_rect(tb_x, tb_y, tb_w, tb_h, 10.0 * s, 1.0, c_border);

        let mut tx = tb_x + 8.0 * s;
        let by = tb_y + 6.0 * s;
        let bh = 28.0 * s;

        for ((kind, lbl), &bw) in tools.into_iter().zip(tool_widths) {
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
                    color: if active { c_accent_txt } else { c_text },
                    align: TextAlign::Center,
                    ..label_style(active)
                },
            );
            self.hits.push(HitRect {
                x: tx,
                y: by,
                w: bw,
                h: bh,
                hit,
            });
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
        let has_window = self.frame.window_selection().is_some();
        let mut rx = tb_x + tb_w - 8.0 * s;
        for ((hit, lbl, _, bg, fg), &bw) in actions.into_iter().zip(action_widths) {
            rx -= bw;
            if rx < tx + 4.0 * s {
                break;
            }
            let enabled = hit != ShotHit::WindowCapture || has_window;
            let hov = enabled && self.hovered == Some(hit);
            let fg = if enabled { fg } else { fg.with_alpha(96) };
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
                    color: if hov { c_accent_txt } else { fg },
                    align: TextAlign::Center,
                    ..label_style(bold_action(hit))
                },
            );
            self.hits.push(HitRect {
                x: rx,
                y: by,
                w: bw,
                h: bh,
                hit,
            });
            rx -= 4.0 * s;
        }

        if self.settings_modal.open {
            let modal_rows = Self::build_settings_rows(&self.app_cfg);
            let title = vexel_i18n::t("ux.shot_set_title");
            let subtitle = app_config_display_path("shot");
            let reset_lbl = vexel_i18n::t("ux.app_set_reset");
            let done_lbl = vexel_i18n::t("ux.app_set_done");
            self.settings_modal.render(
                canvas,
                &mut self.text_engine,
                phys_w as f32,
                phys_h as f32,
                ui_layout_scale(s),
                &self.theme,
                &title,
                &subtitle,
                &reset_lbl,
                &done_lbl,
                &modal_rows,
            );
            full_swizzle = true;
        }

        // Swizzle only changed rects into the persistent BGRA staging buffer
        if full_swizzle {
            canvas.write_wl_shm_argb8888(&mut self.shm_argb);
            self.shm_full_dirty = false;
        } else {
            for &(dx, dy, dw, dh) in &dirty_rects {
                canvas.write_wl_shm_argb8888_rect(&mut self.shm_argb, dx, dy, dw, dh);
            }
        }

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) {
            let copy_len = shm_slice.len().min(self.shm_argb.len());
            shm_slice[..copy_len].copy_from_slice(&self.shm_argb[..copy_len]);
            let wl_surf = &self.surface;
            self.scale.apply(wl_surf, self.width, self.height);
            let _ = buffer.attach_to(wl_surf);
            if full_swizzle || dirty_rects.is_empty() {
                wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            } else {
                for &(dx, dy, dw, dh) in &dirty_rects {
                    let x0 = dx.clamp(0, phys_w as i32);
                    let y0 = dy.clamp(0, phys_h as i32);
                    let x1 = (dx + dw).clamp(0, phys_w as i32);
                    let y1 = (dy + dh).clamp(0, phys_h as i32);
                    if x1 > x0 && y1 > y0 {
                        wl_surf.damage_buffer(x0, y0, x1 - x0, y1 - y0);
                    }
                }
            }
            wl_surf.frame(qh, wl_surf.clone());
            self.frame_pending = true;
            self.last_commit = Instant::now();
            wl_surf.commit();
        }
        self.dirty = false;
    }
}

impl CompositorHandler for ShotApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.base_dirty = true;
            self.shm_full_dirty = true;
            self.dirty = true;
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
    }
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

impl OutputHandler for ShotApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if self.target.as_ref() == Some(&output) {
            self.exit = true;
            // A requested screenshot can still be saved from its frozen pixels.
            // A video must not start on a replacement connected under this name.
            self.frame.output = None;
        }
    }
}

impl LayerShellHandler for ShotApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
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
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for ShotApp {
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
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        if ctrl && !self.modifiers.alt && !shift && event.keysym == Keysym::comma {
            self.settings_modal.toggle();
            self.shm_full_dirty = true;
            self.dirty = true;
            return;
        }
        if self.settings_modal.open {
            if event.keysym == Keysym::Escape {
                self.settings_modal.close();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            return;
        }
        match event.keysym {
            Keysym::Escape => {
                if self.active_draw.is_some() {
                    self.active_draw = None;
                    self.dirty = true;
                } else if self.selection.is_some() {
                    self.selection = None;
                    self.sel_drag = None;
                    self.dirty = true;
                } else {
                    self.exit = true;
                }
            }
            Keysym::Return | Keysym::KP_Enter => self.finish_capture(true, shift, false),
            Keysym::c | Keysym::C if ctrl => self.finish_capture(true, false, false),
            Keysym::s | Keysym::S if ctrl => self.finish_capture(false, true, false),
            Keysym::z | Keysym::Z if ctrl && shift => {
                if let Some(ann) = self.redo_stack.pop() {
                    self.annotations.push(ann);
                    self.base_append = true;
                    self.dirty = true;
                }
            }
            Keysym::y | Keysym::Y if ctrl => {
                if let Some(ann) = self.redo_stack.pop() {
                    self.annotations.push(ann);
                    self.base_append = true;
                    self.dirty = true;
                }
            }
            Keysym::z | Keysym::Z if ctrl => {
                if let Some(ann) = self.annotations.pop() {
                    self.redo_stack.push(ann);
                    self.base_dirty = true;
                    self.dirty = true;
                }
            }
            Keysym::Left => self.nudge_selection(if shift { -10.0 } else { -1.0 }, 0.0),
            Keysym::Right => self.nudge_selection(if shift { 10.0 } else { 1.0 }, 0.0),
            Keysym::Up => self.nudge_selection(0.0, if shift { -10.0 } else { -1.0 }),
            Keysym::Down => self.nudge_selection(0.0, if shift { 10.0 } else { 1.0 }),
            Keysym::f | Keysym::F => {
                self.selection =
                    Some((0.0, 0.0, self.frame.width as f32, self.frame.height as f32));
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
                self.select_window();
            }
            Keysym::o | Keysym::O => self.finish_capture(false, true, true),
            Keysym::t | Keysym::T => self.finish_ocr(),
            Keysym::m | Keysym::M => self.finish_record(),
            _ => {}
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
        modifiers: Modifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for ShotApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let bs = self.scale.factor();
        for ev in events {
            let px = (ev.position.0 * bs) as f32;
            let py = (ev.position.1 * bs) as f32;
            self.cursor_phys = (px, py);

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        if self.settings_modal.on_pointer_motion(px, py, ui_s) {
                            self.shm_full_dirty = true;
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(drag) = self.sel_drag {
                        let (fx, fy) = self.phys_to_frame(px, py);
                        let fw = self.frame.width as f32;
                        let fh = self.frame.height as f32;
                        match drag {
                            SelDragMode::New => {
                                if let Some((x0, y0, _, _)) = self.selection {
                                    self.selection = Some((x0, y0, fx, fy));
                                    self.dirty = true;
                                }
                            }
                            SelDragMode::Move { off_x, off_y, w, h } => {
                                let nx0 = (fx - off_x as f32).clamp(0.0, (fw - w as f32).max(0.0));
                                let ny0 = (fy - off_y as f32).clamp(0.0, (fh - h as f32).max(0.0));
                                self.selection = Some((nx0, ny0, nx0 + w as f32, ny0 + h as f32));
                                self.dirty = true;
                            }
                            SelDragMode::Resize {
                                left,
                                right,
                                top,
                                bottom,
                            } => {
                                if let Some((ax0, ay0, ax1, ay1)) = self.selection {
                                    let mut x0 = ax0.min(ax1);
                                    let mut y0 = ay0.min(ay1);
                                    let mut x1 = ax0.max(ax1);
                                    let mut y1 = ay0.max(ay1);
                                    if left {
                                        x0 = fx.clamp(0.0, (x1 - 8.0).max(0.0));
                                    }
                                    if right {
                                        x1 = fx.clamp((x0 + 8.0).min(fw), fw);
                                    }
                                    if top {
                                        y0 = fy.clamp(0.0, (y1 - 8.0).max(0.0));
                                    }
                                    if bottom {
                                        y1 = fy.clamp((y0 + 8.0).min(fh), fh);
                                    }
                                    self.selection = Some((x0, y0, x1, y1));
                                    self.dirty = true;
                                }
                            }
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
                PointerEventKind::Press { button, .. } if button == BTN_RIGHT => {
                    if self.active_draw.is_some() {
                        self.active_draw = None;
                        self.dirty = true;
                    } else if self.selection.is_some() {
                        self.selection = None;
                        self.sel_drag = None;
                        self.dirty = true;
                    } else {
                        self.exit = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        let (redraw, action) = self.settings_modal.on_pointer_press(px, py, ui_s);
                        if let Some(act) = action {
                            self.handle_settings_action(act);
                        } else if redraw {
                            self.shm_full_dirty = true;
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(hit) = self.hit_test(px, py) {
                        match hit {
                            ShotHit::Tool(t) => {
                                self.tool = t;
                                self.dirty = true;
                            }
                            ShotHit::Color(ci) => {
                                self.color_idx = ci;
                                self.app_cfg.default_color = ci.min(PALETTE.len() - 1);
                                let _ = self.app_cfg.save();
                                self.dirty = true;
                            }
                            ShotHit::Undo => {
                                if let Some(ann) = self.annotations.pop() {
                                    self.redo_stack.push(ann);
                                    self.base_dirty = true;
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
                                self.select_window();
                            }
                            ShotHit::DelayedRecapture => {
                                spawn_via_wm(&format!(
                                    "vexel-shot --delay {}",
                                    self.app_cfg.delay_secs
                                ));
                                self.exit = true;
                            }
                            ShotHit::Copy => self.finish_capture(true, false, false),
                            ShotHit::Save => self.finish_capture(false, true, false),
                            ShotHit::Ocr => self.finish_ocr(),
                            ShotHit::Record => self.finish_record(),
                            ShotHit::OpenViewer => self.finish_capture(false, true, true),
                            ShotHit::Cancel => self.exit = true,
                        }
                        continue;
                    }
                    let (fx, fy) = self.phys_to_frame(px, py);
                    let col = PALETTE[self.color_idx];
                    match self.tool {
                        ToolKind::Select => {
                            if let Some(handle_mode) = self.hit_test_selection_handle(fx, fy) {
                                self.sel_drag = Some(handle_mode);
                            } else {
                                self.selection = Some((fx, fy, fx, fy));
                                self.sel_drag = Some(SelDragMode::New);
                            }
                            self.dirty = true;
                        }
                        ToolKind::Rect => {
                            self.active_draw = Some(Annotation::Rect {
                                x0: fx,
                                y0: fy,
                                x1: fx,
                                y1: fy,
                                color: col,
                            });
                        }
                        ToolKind::Arrow => {
                            self.active_draw = Some(Annotation::Arrow {
                                x0: fx,
                                y0: fy,
                                x1: fx,
                                y1: fy,
                                color: col,
                            });
                        }
                        ToolKind::Highlight => {
                            self.active_draw = Some(Annotation::Highlight {
                                x0: fx,
                                y0: fy,
                                x1: fx,
                                y1: fy,
                                color: col,
                            });
                        }
                        ToolKind::Freehand => {
                            self.active_draw = Some(Annotation::Freehand {
                                points: vec![(fx, fy)],
                                color: col,
                            });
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
                    if self.settings_modal.open {
                        self.settings_modal.on_pointer_release();
                        continue;
                    }
                    self.sel_drag = None;
                    if let Some(ann) = self.active_draw.take() {
                        // Ignore accidental degenerate < 2px clicks so Undo isn't polluted
                        let valid = match &ann {
                            Annotation::Rect { x0, y0, x1, y1, .. }
                            | Annotation::Arrow { x0, y0, x1, y1, .. }
                            | Annotation::Highlight { x0, y0, x1, y1, .. }
                            | Annotation::Blur { x0, y0, x1, y1, .. } => {
                                (x1 - x0).abs().hypot((y1 - y0).abs()) >= 2.0
                            }
                            Annotation::Freehand { points, .. } => points.len() >= 2,
                        };
                        if valid {
                            self.annotations.push(ann);
                            self.redo_stack.clear();
                            self.base_append = true;
                        }
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for ShotApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(ShotApp);
vexel_ui::delegate_fractional_scale!(ShotApp);

impl vexel_ui::FractionalScaleHandler for ShotApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.base_dirty = true;
        self.shm_full_dirty = true;
        self.dirty = true;
    }
}
delegate_output!(ShotApp);
delegate_shm!(ShotApp);
delegate_seat!(ShotApp);
delegate_keyboard!(ShotApp);
delegate_pointer!(ShotApp);
delegate_layer!(ShotApp);
delegate_registry!(ShotApp);

impl ProvidesRegistryState for ShotApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

type Rect = (i32, i32, i32, i32);

fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.0.max(b.0);
    let y0 = a.1.max(b.1);
    let x1 = (a.0 + a.2).min(b.0 + b.2);
    let y1 = (a.1 + a.3).min(b.1 + b.3);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

fn union_rect(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let x0 = a.0.min(b.0);
            let y0 = a.1.min(b.1);
            let x1 = (a.0 + a.2).max(b.0 + b.2);
            let y1 = (a.1 + a.3).max(b.1 + b.3);
            Some((x0, y0, x1 - x0, y1 - y0))
        }
        (a, b) => a.or(b),
    }
}

/// Gap between two toolbar buttons and around the colour swatches, before scaling.
const TOOLBAR_GAP: f32 = 4.0;
/// Space at both ends of the toolbar, before scaling.
const TOOLBAR_MARGIN: f32 = 8.0;
/// Width of one colour swatch with its gap, before scaling.
const SWATCH_PITCH: f32 = 24.0;

/// Widths of the toolbar and its buttons at scale `s`. `buttons` holds the preferred width
/// (before scaling) and the measured label width of each button. Every button is wide enough
/// for its label; where the screen is too narrow for that, the padding shrinks first.
fn toolbar_widths(buttons: &[(f32, f32)], max_w: f32, s: f32) -> (f32, Vec<f32>) {
    let fixed = (TOOLBAR_MARGIN * 2.0
        + TOOLBAR_GAP * (buttons.len() + 1) as f32
        + SWATCH_PITCH * PALETTE.len() as f32)
        * s;
    let total = |widths: &[f32]| fixed + widths.iter().sum::<f32>();

    let roomy: Vec<f32> = buttons
        .iter()
        .map(|&(preferred, label)| (preferred * s).max(label.ceil() + 12.0 * s))
        .collect();
    // A pixel to spare, or rounding would push the last button out.
    let bar = total(&roomy) + s;
    if bar <= max_w {
        return (bar.max(1060.0 * s).min(max_w), roomy);
    }
    let tight: Vec<f32> = buttons
        .iter()
        .map(|&(_, label)| label.ceil() + 6.0 * s)
        .collect();
    (max_w, tight)
}

/// The four strips of `sel_box` (the selection padded by `pad` on each side) that hold the
/// selection frame and its handles, leaving out the selection's inside.
fn frame_strips(sel_box: Rect, sel: Option<Rect>) -> Vec<Rect> {
    let (bx, by, bw, bh) = sel_box;
    let Some((sx, sy, sw, sh)) = sel else {
        return vec![sel_box];
    };
    let pad = (sx - bx).max(0);
    let band = pad * 2;
    if band * 2 >= sw.min(sh) {
        // A small selection: its frame strips would cover it anyway.
        return vec![sel_box];
    }
    vec![
        (bx, by, bw, band),
        (bx, sy + sh - pad, bw, band),
        (bx, by + band, band, bh - band * 2),
        (sx + sw - pad, by + band, band, bh - band * 2),
    ]
}

/// `--full`: saves the whole picture without showing the overlay, and says how it went.
fn save_full_screenshot(
    frame: &CapturedFrame,
    app_cfg: &ShotAppConfig,
    notify: impl FnOnce(&str, &str, &str),
) -> bool {
    let png = match encode_cropped_png(frame, 0, 0, frame.width, frame.height, &[]) {
        Ok(png) => png,
        Err(err) => {
            error!("{err}");
            notify("VEXEL Shot", &err, "");
            return false;
        }
    };
    export_png(
        &png,
        frame.width,
        frame.height,
        app_cfg.save_dir.as_deref(),
        app_cfg.copy_after_save,
        true,
        notify,
    )
    .is_some()
}

/// One notification reports both results. A failed clipboard-only request
/// still falls back to a file, and the user now sees where to find it.
fn export_png(
    png: &[u8],
    w: u32,
    h: u32,
    dir: Option<&str>,
    copy: bool,
    save: bool,
    notify: impl FnOnce(&str, &str, &str),
) -> Option<std::path::PathBuf> {
    // Publish an explicitly requested file before waiting on a clipboard owner.
    let save_file = || {
        let path = default_screenshot_path_in(dir);
        save_png_file(&path, png).map_err(|err| {
            error!(error = %err, path = %path.display(), "failed to save screenshot");
            format!("{}: {err}", path.display())
        })
    };
    let mut file = save.then(save_file);
    let copied = copy.then(|| copy_png_to_clipboard(png));
    if file.is_none() && copied == Some(false) {
        file = Some(save_file());
    }
    let mut messages = Vec::new();
    if let Some(ok) = copied {
        messages.push(vexel_i18n::t(if ok {
            "ux.copied_toast"
        } else {
            "ux.copy_failed"
        }));
    }
    let mut saved = None;
    if let Some(result) = file {
        match result {
            Ok(actual) => {
                info!(path = %actual.display(), width = w, height = h, "saved screenshot PNG");
                messages.push(vexel_i18n::tf(
                    "ux.saved_toast",
                    &[("path", &actual.display().to_string())],
                ));
                saved = Some(actual);
            }
            Err(message) => messages.insert(0, message),
        }
    }
    if let Some(summary) = messages.first() {
        let body = messages
            .get(1)
            .cloned()
            .unwrap_or_else(|| format!("{w} × {h} px"));
        notify("VEXEL Shot", summary, &body);
    }
    saved
}

fn main() {
    vexel_ui::mem::tune_allocator();
    if std::env::args().any(|a| a == "--pick-source") {
        vexel_i18n::init();
        // stdout is the answer to the portal, so nothing else may go there.
        if let Err(err) = pick::run() {
            eprintln!("vexel-shot --pick-source: {err}");
            std::process::exit(1);
        }
        return;
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let stop_only = args.iter().any(|a| a == "--stop");
    match stop_active_recording() {
        Ok(Some(path)) => {
            info!(path = %path, "stopped active screen recording");
            send_desktop_notification_and_wait(
                "VEXEL Shot",
                &vexel_i18n::tf("shot.rec_stopped", &[("path", &path)]),
                "",
            );
            return;
        }
        Ok(None) if stop_only => return,
        Ok(None) => {}
        Err(error) => {
            error!(%error, "failed to stop screen recording");
            send_desktop_notification_and_wait(
                "VEXEL Shot",
                &vexel_i18n::t("shot.rec_stop_failed"),
                &error,
            );
            std::process::exit(1);
        }
    }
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

    let frame = match request_wm_capture(!full_only) {
        Ok(f) => f,
        Err(err) => {
            error!("Screenshot capture failed: {err}");
            send_desktop_notification_and_wait("VEXEL Shot", &err, "");
            std::process::exit(1);
        }
    };

    let app_cfg = ShotAppConfig::load();
    if full_only {
        if !save_full_screenshot(&frame, &app_cfg, send_desktop_notification_and_wait) {
            std::process::exit(1);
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
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&wl_surface, &qh);

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });

    let mut app = ShotApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        surface: wl_surface.clone(),
        target: None,
        pool,
        width: 1280,
        height: 720,
        scale,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        color_idx: app_cfg.default_color.min(PALETTE.len() - 1),
        app_cfg,
        settings_modal: SettingsModalState::new(),
        frame,
        selection: None,
        tool: ToolKind::Select,
        annotations: Vec::new(),
        redo_stack: Vec::new(),
        active_draw: None,
        sel_drag: None,

        cursor_phys: (0.0, 0.0),
        hovered: None,
        hits: Vec::with_capacity(32),
        modifiers: Modifiers::default(),

        text_engine: TextEngine::new(),
        canvas: None,
        base_scaled: None,
        base_bright: None,
        base_dimmed: None,
        base_dirty: true,
        base_append: false,
        shm_argb: Vec::new(),
        shm_full_dirty: true,
        prev_sel_box: None,
        prev_badge_box: None,
        prev_crosshair: None,
        prev_toolbar_box: None,
        prev_ann_box: None,
        prev_sel_rect: None,
        frame_pending: false,
        last_commit: Instant::now() - Duration::from_secs(1),
        finish: None,
        pointer: None,
        keyboard: None,
    };

    // The pointer can cross a monitor boundary between the frame request and
    // this commit. Bind the overlay to the output that supplied the pixels.
    if app.frame.output.is_some() {
        if let Err(e) = event_queue.roundtrip(&mut app) {
            error!("Could not list Wayland outputs: {e}");
            std::process::exit(1);
        }
        let name = app.frame.output.as_ref().map(|o| o.name.as_str());
        app.target = app
            .output_state
            .outputs()
            .find(|o| app.output_state.info(o).and_then(|i| i.name).as_deref() == name);
        if app.target.is_none() {
            send_desktop_notification_and_wait(
                "VEXEL Shot",
                &vexel_i18n::t("shot.err_output_changed"),
                "",
            );
            std::process::exit(1);
        }
    }
    let layer = layer_shell.create_layer_surface(
        &qh,
        wl_surface,
        Layer::Overlay,
        Some("vexel-shot"),
        app.target.as_ref(),
    );
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.set_size(0, 0);
    layer.commit();

    info!("vexel-shot snipping overlay active");

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }
        let can_present =
            !app.frame_pending || app.last_commit.elapsed() >= Duration::from_millis(33);
        if app.dirty && app.configured && can_present {
            app.render(&qh);
        }
        let _ = conn.flush();
        if app.exit {
            break;
        }

        let poll_ms = if app.dirty && app.frame_pending {
            8
        } else {
            250
        };
        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 {
                if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
                    if guard.read().is_err() {
                        break;
                    }
                } else {
                    drop(guard);
                }
            } else {
                drop(guard);
            }
        }
    }

    if let Some(action) = app.finish.take() {
        // Unmap the overlay before the slow part: encoding a 4K PNG, feeding the clipboard
        // history or running OCR takes long enough that the frozen, dimmed screenshot
        // would otherwise sit on the screen with nothing reacting to input.
        let surface = &app.surface;
        surface.attach(None, 0, 0);
        surface.commit();
        let _ = conn.flush();
        app.run_finish(action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_capture_succeeds_only_when_it_writes_a_png() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("shots");
        let cfg = ShotAppConfig {
            save_dir: Some(target.to_string_lossy().into_owned()),
            copy_after_save: false,
            ..Default::default()
        };
        let mut frame = CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 255],
            output: None,
            window: None,
        };
        let mut notices = Vec::new();
        let mut notify = |_: &str, summary: &str, _: &str| notices.push(summary.to_owned());
        std::fs::write(&target, b"existing").unwrap();
        assert!(!save_full_screenshot(&frame, &cfg, &mut notify));
        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
        std::fs::remove_file(&target).unwrap();
        assert!(save_full_screenshot(&frame, &cfg, &mut notify));
        frame.rgba.clear();
        assert!(!save_full_screenshot(&frame, &cfg, &mut notify));
        let files = std::fs::read_dir(&target)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(files.len(), 1);
        let png = files[0].path();
        assert!(std::fs::read(&png).unwrap().starts_with(b"\x89PNG"));
        assert_eq!(notices.len(), 3);
        assert!(notices[0].contains(target.to_str().unwrap()));
        assert!(notices[1].contains(png.to_str().unwrap()));
        assert_eq!(notices[2], vexel_i18n::t("shot.err_incomplete_buffer"));
    }

    /// (preferred width, label width) of the German toolbar at scale 1.
    const GERMAN: [(f32, f32); 16] = [
        (58.0, 42.0),
        (58.0, 43.0),
        (58.0, 27.0),
        (58.0, 40.0),
        (58.0, 24.0),
        (58.0, 41.0),
        (38.0, 19.0),
        (46.0, 25.0),
        (48.0, 28.0),
        (44.0, 24.0),
        (70.0, 54.0),
        (66.0, 51.0),
        (34.0, 12.0),
        (54.0, 40.0),
        (38.0, 21.0),
        (42.0, 61.0),
    ];

    fn used(widths: &[f32]) -> f32 {
        widths.iter().sum::<f32>() + 8.0 * 2.0 + 4.0 * 17.0 + 24.0 * 5.0
    }

    #[test]
    fn toolbar_buttons_are_as_wide_as_their_labels() {
        for max_w in [1896.0, 1256.0, 1000.0] {
            let (bar, widths) = toolbar_widths(&GERMAN, max_w, 1.0);
            for (&(_, label), &w) in GERMAN.iter().zip(&widths) {
                assert!(w >= label + 6.0, "{w} for a label of {label} at {max_w}");
            }
            assert!(used(&widths) < bar && bar <= max_w, "at {max_w}");
        }
        // With room to spare the short labels keep their usual button size.
        assert_eq!(toolbar_widths(&GERMAN, 1896.0, 1.0).1[0], 58.0);
        // Everything grows with the scale.
        let double = GERMAN.map(|(w, label)| (w, label * 2.0));
        let (bar, widths) = toolbar_widths(&GERMAN, 1896.0, 1.0);
        let (bar2, widths2) = toolbar_widths(&double, 3792.0, 2.0);
        assert_eq!(bar2, bar * 2.0);
        assert_eq!(widths2, widths.iter().map(|w| w * 2.0).collect::<Vec<_>>());
    }
}
