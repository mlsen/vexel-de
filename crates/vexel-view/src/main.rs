mod loader;
mod pdf;
mod pdf_input;
mod pdf_layout;
mod pdf_text;
mod pdf_ui;
mod pdf_view;
mod save;
mod session;
mod toolbar;
mod ui;
mod waker;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::protocols::wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{
    app_config_display_path, IpcMethod, IpcRequest, IpcResponse, Theme, ViewAppConfig,
};
use vexel_ui::{
    query_wm_locale, ui_layout_scale, Canvas, KeyRepeater, SettingRow, SettingsModalHit,
    SettingsModalState, TextEngine,
};
use wayland_client::{
    delegate_noop,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::loader::{parse_basic_exif, scan_folder_images, DecodedImage, ExifTag, ImagePrefetcher};
use crate::pdf_ui::PdfRenderer;
use crate::pdf_view::PdfView;
use crate::save::{SaveDone, SaveError, SaveJob, Saved, Saver};
use crate::session::EditSession;
use crate::ui::{Answer, Question, RenderDamage, ViewHit, ViewRenderer};

const BTN_LEFT: u32 = 0x110;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    Step(isize),
    Jump(usize),
    Close,
    /// Save over the original.
    Save,
}

/// A queued Ctrl+S must run before leaving, even when the clipboard is busy.
#[derive(Default)]
struct AfterSave {
    save: bool,
    leave: Option<PendingAction>,
}

impl AfterSave {
    fn next(&mut self, modified: bool, overwrite_failed: bool) -> Option<PendingAction> {
        if overwrite_failed {
            *self = Self::default();
            return None;
        }
        if std::mem::take(&mut self.save) && modified {
            return Some(PendingAction::Save);
        }
        self.leave.take()
    }
}

/// A question the user has to answer before anything else happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    /// Discard the edits and go on with the action?
    Discard(PendingAction),
    /// The original cannot be overwritten, see [`SaveError::ManyImages`].
    CopyInstead,
    /// Another program has changed the file, see [`SaveError::Changed`].
    ReplaceChanged,
}

impl Dialog {
    fn question(self) -> Question {
        match self {
            Dialog::Discard(_) => Question::Discard,
            Dialog::CopyInstead => Question::CopyInstead,
            Dialog::ReplaceChanged => Question::ReplaceChanged,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum CropDrag {
    New,
    /// `(last_img_x, last_img_y)`
    Move(f64, f64),
    /// Handle index 0..8 (0=TL, 1=T, 2=TR, 3=R, 4=BR, 5=B, 6=BL, 7=L)
    Resize(u8),
}

#[derive(Debug, Parser)]
#[command(
    name = "vexel-view",
    about = "VEXEL DE High-Performance Wayland Image Viewer & Quick Editor"
)]
struct Cli {
    /// Image file, PDF or folder to open (defaults to ~/Pictures or current directory)
    #[arg(default_value = "")]
    path: String,
}

struct ViewApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    xdg_shell: XdgShell,

    window: Window,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    app_cfg: ViewAppConfig,
    settings_modal: SettingsModalState,
    images: Vec<PathBuf>,
    index: usize,
    prefetcher: ImagePrefetcher,
    /// Signalled by the decode and save threads after each finished image; part of the poll set.
    decode_waker: waker::Waker,
    session: EditSession,
    /// The image at `index` is being decoded; the previous one stays on screen meanwhile.
    loading: bool,
    error_msg: Option<String>,
    saver: Saver,
    after_save: AfterSave,
    dialog: Option<Dialog>,
    fullscreen: bool,

    // Viewport transform in physical buffer pixels relative to viewport origin!
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    auto_fit: bool,
    crop_mode: bool,
    crop_rect: Option<(f64, f64, f64, f64)>,
    crop_drag: Option<CropDrag>,
    show_info: bool,
    exif_tags: Vec<(ExifTag, String)>,
    slideshow: bool,
    /// When the image on screen was shown, or the slideshow was started.
    slide_since: Instant,
    /// `None` if the compositor has no way to keep the screen on.
    idle_manager: Option<ZwpIdleInhibitManagerV1>,
    /// Keeps the screen on and unlocked while it exists.
    idle_inhibitor: Option<ZwpIdleInhibitorV1>,

    status_msg: String,
    status_until: Option<Instant>,
    last_title: String,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    frame_pending_since: Option<Instant>,

    text_engine: TextEngine,
    renderer: ViewRenderer,
    canvas: Option<Canvas>,
    shm_argb: Vec<u8>,
    shm_full_dirty: bool,
    img_generation: u64,
    theme_generation: u64,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    held_nav: Option<(Keysym, Instant, Instant)>,
    /// Key held in the PDF search field.
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    zap_dir: isize,
    /// PDF mode: set when the app was opened on a PDF; images are then unused.
    pdf: Option<PdfView>,
    pdf_renderer: PdfRenderer,
    pointer_pos: (f64, f64),
    dragging: bool,
    drag_last_pos: (f64, f64),
    last_click: Option<Instant>,
}

impl ViewApp {
    fn bump_img_gen(&mut self) {
        self.img_generation = self.img_generation.wrapping_add(1);
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + Duration::from_secs(4));
        self.dirty = true;
    }

    fn viewport_size_phys(&self) -> (f64, f64) {
        let bs = self.scale.factor();
        let (pw, ph) = self.scale.buffer_size(self.width, self.height);
        let vp = ViewRenderer::viewport_rect_for(
            pw as i32,
            ph as i32,
            vexel_ui::ui_layout_scale(bs as f32),
        );
        (vp.w.max(1) as f64, vp.h.max(1) as f64)
    }

    fn on_scale_changed(&mut self) {
        self.shm_full_dirty = true;
        if self.auto_fit {
            self.fit_to_window();
        } else {
            self.dirty = true;
        }
    }

    fn fit_to_window(&mut self) {
        let Some(ref img) = self.session.current else {
            return;
        };
        let (vw, vh) = self.viewport_size_phys();
        let z = self.fit_zoom(img);
        self.zoom = z;
        self.pan_x = (vw - img.width as f64 * z) * 0.5;
        self.pan_y = (vh - img.height as f64 * z) * 0.5;
        self.auto_fit = true;
        self.dirty = true;
    }

    /// Zoom at which the whole image is visible.
    fn fit_zoom(&self, img: &DecodedImage) -> f64 {
        let (vw, vh) = self.viewport_size_phys();
        let pad = 28.0 * self.scale.factor();
        fit_zoom((vw - pad, vh - pad), (img.width, img.height))
    }

    fn zoom_to_100(&mut self) {
        let Some(ref img) = self.session.current else {
            return;
        };
        let (vw, vh) = self.viewport_size_phys();
        self.zoom = 1.0;
        self.pan_x = (vw - img.width as f64) * 0.5;
        self.pan_y = (vh - img.height as f64) * 0.5;
        self.auto_fit = false;
        self.dirty = true;
    }

    /// Zooms smoothly anchored at the exact physical cursor position `(cursor_logical_x, cursor_logical_y)`!
    fn zoom_at_cursor(&mut self, factor: f64, cursor_logical_x: f64, cursor_logical_y: f64) {
        let Some(ref img) = self.session.current else {
            return;
        };
        let bs = self.scale.factor();
        let (pw, ph) = self.scale.buffer_size(self.width, self.height);
        let vp = ViewRenderer::viewport_rect_for(
            pw as i32,
            ph as i32,
            vexel_ui::ui_layout_scale(bs as f32),
        );
        let cx = cursor_logical_x * bs - vp.x as f64;
        let cy = cursor_logical_y * bs - vp.y as f64;
        let old_zoom = self.zoom;
        let new_zoom = manual_zoom(old_zoom * factor, self.fit_zoom(img));
        if (new_zoom - old_zoom).abs() < 1e-6 {
            return;
        }
        let img_x = (cx - self.pan_x) / old_zoom;
        let img_y = (cy - self.pan_y) / old_zoom;
        self.zoom = new_zoom;
        self.pan_x = cx - img_x * new_zoom;
        self.pan_y = cy - img_y * new_zoom;
        self.clamp_pan();
        self.auto_fit = false;
        self.dirty = true;
    }

    fn clamp_pan(&mut self) {
        let Some(ref img) = self.session.current else {
            return;
        };
        let (vw, vh) = self.viewport_size_phys();
        let img_w = img.width as f64 * self.zoom;
        let img_h = img.height as f64 * self.zoom;
        let margin = 48.0 * self.scale.factor();
        if img_w <= vw {
            self.pan_x = (vw - img_w) * 0.5;
        } else {
            self.pan_x = self.pan_x.clamp(vw - img_w - margin, margin);
        }
        if img_h <= vh {
            self.pan_y = (vh - img_h) * 0.5;
        } else {
            self.pan_y = self.pan_y.clamp(vh - img_h - margin, margin);
        }
    }

    /// Whether the picture on screen may be edited, saved or copied. Not while the next one
    /// loads: the old picture is still visible then, but no longer the selected one.
    fn image_ready(&self) -> bool {
        !self.loading && self.session.current.is_some()
    }

    /// Left text of the status bar; empty for the facts about the image.
    fn status_text(&self) -> String {
        if self.loading {
            return vexel_i18n::t("view.loading");
        }
        match self.saver.running() {
            Some(SaveJob::Clipboard(_)) => vexel_i18n::t("view.copying"),
            Some(_) => vexel_i18n::t("view.saving"),
            None => self.status_msg.clone(),
        }
    }

    fn edit_image(&mut self, status: String, change: impl FnOnce(&mut DecodedImage) -> bool) {
        if self.image_ready() && self.session.edit(change) {
            self.image_changed();
            self.set_status(status);
        }
    }

    fn undo_edit(&mut self) {
        if self.image_ready() && self.session.undo() {
            self.image_changed();
            self.set_status(vexel_i18n::t("ux.btn_undo"));
        }
    }

    fn image_changed(&mut self) {
        self.bump_img_gen();
        if self.auto_fit {
            self.fit_to_window();
        } else {
            self.clamp_pan();
            self.dirty = true;
        }
    }

    fn request_step_image(&mut self, delta: isize) {
        if self.images.len() <= 1 {
            return;
        }
        self.request(PendingAction::Step(delta));
    }

    fn request_jump_image(&mut self, target: usize) {
        if target >= self.images.len() || target == self.index {
            return;
        }
        self.request(PendingAction::Jump(target));
    }

    fn request_close_window(&mut self) {
        self.request(PendingAction::Close);
    }

    /// Whether leaving the image now would lose something.
    fn unsaved(&self) -> bool {
        self.session.modified() || self.overwriting()
    }

    fn overwriting(&self) -> bool {
        matches!(self.saver.running(), Some(SaveJob::Overwrite { .. }))
    }

    fn request(&mut self, action: PendingAction) {
        let saving = self.saver.running().is_some();
        if saving && (self.unsaved() || action == PendingAction::Close) {
            self.after_save.leave = Some(action);
            self.held_nav = None;
        } else if self.unsaved() {
            self.ask(Dialog::Discard(action));
        } else {
            self.perform(action);
        }
    }

    fn perform(&mut self, action: PendingAction) {
        match action {
            PendingAction::Step(d) => self.step_image(d),
            PendingAction::Jump(idx) => {
                self.index = idx;
                self.load_current();
            }
            PendingAction::Close => self.exit = true,
            PendingAction::Save => self.save_overwrite(),
        }
    }

    fn ask(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.renderer.hovered_answer = None;
        self.renderer.focused_answer = dialog.question().first_focus();
        self.held_nav = None;
        self.dirty = true;
    }

    /// Enter and Space press the button with the ring, Tab and the arrows move it.
    fn dialog_key(&mut self, dialog: Dialog, sym: Keysym) {
        let focus = self.renderer.focused_answer;
        let (by, wrap) = match sym {
            Keysym::Escape => return self.answer_dialog(Answer::Cancel),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => return self.answer_dialog(focus),
            Keysym::Tab => (1, true),
            Keysym::ISO_Left_Tab => (-1, true),
            Keysym::Left => (-1, false),
            Keysym::Right => (1, false),
            _ => return,
        };
        self.renderer.focused_answer = dialog.question().move_focus(focus, by, wrap);
        self.dirty = true;
    }

    fn answer_dialog(&mut self, answer: Answer) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.dirty = true;
        if answer == Answer::Cancel {
            return;
        }
        match dialog {
            Dialog::Discard(action) => self.perform(action),
            Dialog::CopyInstead => self.save_copy(),
            Dialog::ReplaceChanged if answer == Answer::Copy => self.save_copy(),
            Dialog::ReplaceChanged => self.start_save(SaveJob::Overwrite { force: true }),
        }
    }

    /// File name of the image at the current position (which may still be loading, or may
    /// have failed to load).
    fn current_name(&self) -> String {
        self.images
            .get(self.index)
            .map(|p| file_name(p))
            .unwrap_or_default()
    }

    fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            self.window.set_fullscreen(None);
        } else {
            self.window.unset_fullscreen();
        }
        self.dirty = true;
    }

    fn copy_image_to_clipboard(&mut self) {
        let clip_dir = std::env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        self.start_save(SaveJob::Clipboard(clip_dir));
    }

    fn hit_test_crop_handle(&self, logical_x: f64, logical_y: f64) -> Option<CropDrag> {
        let (ix0, iy0, ix1, iy1) = self.crop_rect?;
        let bs = self.scale.factor();
        let (pw, ph) = self.scale.buffer_size(self.width, self.height);
        let vp = ViewRenderer::viewport_rect_for(
            pw as i32,
            ph as i32,
            vexel_ui::ui_layout_scale(bs as f32),
        );
        let px = logical_x * bs;
        let py = logical_y * bs;
        let sx0 = vp.x as f64 + self.pan_x + ix0.min(ix1) * self.zoom;
        let sy0 = vp.y as f64 + self.pan_y + iy0.min(iy1) * self.zoom;
        let sx1 = vp.x as f64 + self.pan_x + ix0.max(ix1) * self.zoom;
        let sy1 = vp.y as f64 + self.pan_y + iy0.max(iy1) * self.zoom;
        if (sx1 - sx0) < 8.0 || (sy1 - sy0) < 8.0 {
            return None;
        }
        let tol = 11.0 * bs;
        let near_l = (px - sx0).abs() <= tol && py >= sy0 - tol && py <= sy1 + tol;
        let near_r = (px - sx1).abs() <= tol && py >= sy0 - tol && py <= sy1 + tol;
        let near_t = (py - sy0).abs() <= tol && px >= sx0 - tol && px <= sx1 + tol;
        let near_b = (py - sy1).abs() <= tol && px >= sx0 - tol && px <= sx1 + tol;
        let handle = match (near_l, near_r, near_t, near_b) {
            (true, _, true, _) => Some(0),
            (_, true, true, _) => Some(2),
            (_, true, _, true) => Some(4),
            (true, _, _, true) => Some(6),
            (_, _, true, _) => Some(1),
            (_, true, _, _) => Some(3),
            (_, _, _, true) => Some(5),
            (true, _, _, _) => Some(7),
            _ => None,
        };
        if let Some(h) = handle {
            return Some(CropDrag::Resize(h));
        }
        if px >= sx0 && px <= sx1 && py >= sy0 && py <= sy1 {
            let (ix, iy) = self.screen_to_img_coords(logical_x, logical_y)?;
            return Some(CropDrag::Move(ix, iy));
        }
        None
    }

    /// Rebuilds the decode queue for the current position: the current image first (unless
    /// it is cached), then the neighbours in zap direction. Older queued requests are
    /// dropped, so holding ← / → never makes the landed-on image wait behind stale ones.
    fn schedule_decodes(&mut self) {
        let len = self.images.len();
        let Some(current) = self.images.get(self.index) else {
            return;
        };
        let mut neighbours = Vec::with_capacity(4);
        if len > 1 {
            let dir = if self.zap_dir < 0 { -1isize } else { 1isize };
            for off in [dir, dir * 2, dir * 3, -dir] {
                let idx = ((self.index as isize + off).rem_euclid(len as isize)) as usize;
                if idx != self.index && !neighbours.contains(&self.images[idx]) {
                    neighbours.push(self.images[idx].clone());
                }
            }
        }
        self.prefetcher.schedule(current, &neighbours);
    }

    fn load_current(&mut self) {
        self.session.leave();
        self.error_msg = None;
        self.crop_mode = false;
        self.crop_rect = None;
        self.crop_drag = None;
        let Some(path) = self.images.get(self.index).cloned() else {
            self.session.show(None);
            self.bump_img_gen();
            self.exif_tags.clear();
            self.loading = false;
            self.dirty = true;
            return;
        };
        if let Some(cached) = self.prefetcher.get_cached(&path) {
            self.show_image(cached);
            self.schedule_decodes();
            return;
        }

        self.loading = true;
        self.schedule_decodes();
        self.dirty = true;
    }

    fn show_image(&mut self, img: Arc<DecodedImage>) {
        self.exif_tags = img
            .source
            .exif
            .as_deref()
            .map(parse_basic_exif)
            .unwrap_or_default();
        self.session.show(Some(img));
        self.bump_img_gen();
        self.loading = false;
        self.slide_since = Instant::now();
        self.error_msg = None;
        if self.app_cfg.auto_fit {
            self.fit_to_window();
        } else {
            self.zoom_to_100();
        }
    }

    fn show_load_error(&mut self, err: String) {
        self.exif_tags.clear();
        self.session.show(None);
        self.bump_img_gen();
        self.loading = false;
        self.slide_since = Instant::now();
        self.error_msg = Some(err);
        self.dirty = true;
    }

    fn step_image(&mut self, delta: isize) {
        let len = self.images.len();
        if len <= 1 {
            return;
        }
        self.zap_dir = if delta < 0 { -1 } else { 1 };
        let next = ((self.index as isize + delta).rem_euclid(len as isize)) as usize;
        self.index = next;
        self.load_current();
    }

    fn process_key_repeat(&mut self) {
        let Some((sym, next_at, _)) = self.held_nav else {
            return;
        };
        let now = Instant::now();
        if now < next_at {
            return;
        }
        self.held_nav = Some((sym, now + Duration::from_millis(45), now));
        if let Some(pdf) = self.pdf.as_mut() {
            pdf_input::nav_key(pdf, sym, self.modifiers.shift);
            self.dirty = true;
            return;
        }
        match sym {
            Keysym::Right | Keysym::space | Keysym::Page_Down => {
                self.request_step_image(1);
            }
            Keysym::Left | Keysym::BackSpace | Keysym::Page_Up => {
                self.request_step_image(-1);
            }
            Keysym::plus | Keysym::equal | Keysym::KP_Add => {
                let (cx, cy) = (self.width as f64 * 0.5, self.height as f64 * 0.5);
                self.zoom_at_cursor(1.15, cx, cy);
            }
            Keysym::minus | Keysym::KP_Subtract => {
                let (cx, cy) = (self.width as f64 * 0.5, self.height as f64 * 0.5);
                self.zoom_at_cursor(1.0 / 1.15, cx, cy);
            }
            _ => {}
        }
    }

    fn screen_to_img_coords(&self, logical_x: f64, logical_y: f64) -> Option<(f64, f64)> {
        let img = self.session.current.as_ref()?;
        let bs = self.scale.factor();
        let (pw, ph) = self.scale.buffer_size(self.width, self.height);
        let vp = ViewRenderer::viewport_rect_for(
            pw as i32,
            ph as i32,
            vexel_ui::ui_layout_scale(bs as f32),
        );
        let px = logical_x * bs - vp.x as f64;
        let py = logical_y * bs - vp.y as f64;
        let ix = ((px - self.pan_x) / self.zoom).clamp(0.0, img.width as f64);
        let iy = ((py - self.pan_y) / self.zoom).clamp(0.0, img.height as f64);
        Some((ix, iy))
    }

    fn apply_crop(&mut self) {
        let Some((x0, y0, x1, y1)) = self.crop_rect.take() else {
            self.crop_mode = false;
            self.dirty = true;
            return;
        };
        let cx = x0.min(x1).round().max(0.0) as u32;
        let cy = y0.min(y1).round().max(0.0) as u32;
        let cw = (x1 - x0).abs().round() as u32;
        let ch = (y1 - y0).abs().round() as u32;
        if cw < 4 || ch < 4 {
            self.set_status(vexel_i18n::t("view.status_crop_too_small"));
            return;
        }
        if self.image_ready() && self.session.edit(|img| img.crop(cx, cy, cw, ch)) {
            self.bump_img_gen();
            self.crop_mode = false;
            self.fit_to_window();
            self.set_status(vexel_i18n::tf(
                "view.status_cropped",
                &[("w", &cw.to_string()), ("h", &ch.to_string())],
            ));
        }
    }

    fn set_crop_mode(&mut self, on: bool) {
        if on && !self.image_ready() {
            return;
        }
        self.crop_mode = on;
        self.crop_rect = None;
        self.crop_drag = None;
        self.dirty = true;
    }

    fn save_app_cfg(&mut self) {
        if let Err(err) = self.app_cfg.save() {
            warn!(error = %err, "failed to save view.kdl");
        }
    }

    fn build_settings_rows(app_cfg: &ViewAppConfig) -> Vec<SettingRow> {
        vec![
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_view"),
            },
            SettingRow::Toggle {
                id: 1,
                label: vexel_i18n::t("ux.view_set_auto_fit"),
                desc: None,
                value: app_cfg.auto_fit,
            },
            SettingRow::Toggle {
                id: 2,
                label: vexel_i18n::t("ux.view_set_show_info"),
                desc: None,
                value: app_cfg.show_info,
            },
            SettingRow::Choice {
                id: 3,
                label: vexel_i18n::t("ux.view_set_slideshow"),
                desc: None,
                options: vec![
                    ("2".into(), "2s".into()),
                    ("3".into(), "3s".into()),
                    ("4".into(), "4s".into()),
                    ("6".into(), "6s".into()),
                    ("10".into(), "10s".into()),
                ],
                selected: app_cfg.slideshow_secs.to_string(),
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
                self.app_cfg = ViewAppConfig::default();
                self.show_info = self.app_cfg.show_info;
                self.auto_fit = self.app_cfg.auto_fit;
                if self.auto_fit {
                    self.fit_to_window();
                } else {
                    self.zoom_to_100();
                }
                self.save_app_cfg();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            SettingsModalHit::Toggle(1) => {
                self.app_cfg.auto_fit = !self.app_cfg.auto_fit;
                self.auto_fit = self.app_cfg.auto_fit;
                if self.auto_fit {
                    self.fit_to_window();
                } else {
                    self.zoom_to_100();
                }
                self.save_app_cfg();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            SettingsModalHit::Toggle(2) => {
                self.app_cfg.show_info = !self.app_cfg.show_info;
                self.show_info = self.app_cfg.show_info;
                self.save_app_cfg();
                self.shm_full_dirty = true;
                self.dirty = true;
            }
            SettingsModalHit::Choice(3, val) => {
                if let Ok(secs) = val.parse::<u64>() {
                    self.app_cfg.slideshow_secs = secs.clamp(1, 60);
                    self.save_app_cfg();
                    self.shm_full_dirty = true;
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn toggle_slideshow(&mut self) {
        if self.images.len() <= 1 {
            self.set_status(vexel_i18n::t("view.status_slideshow_min"));
            return;
        }
        self.slideshow = !self.slideshow;
        self.slide_since = Instant::now();
        if self.slideshow {
            let secs = self.app_cfg.slideshow_secs.clamp(1, 60).to_string();
            self.set_status(vexel_i18n::tf(
                "view.status_slideshow_start",
                &[("secs", &secs)],
            ));
        } else {
            self.set_status(vexel_i18n::t("view.status_slideshow_pause"));
        }
    }

    /// The slideshow moves on by itself. It waits while there are unsaved edits.
    fn slideshow_running(&self) -> bool {
        self.slideshow && !self.unsaved()
    }

    /// When the slideshow shows the next image.
    fn next_slide_at(&self) -> Option<Instant> {
        self.slideshow_running()
            .then(|| next_slide_at(self.slide_since, self.app_cfg.slideshow_secs, self.loading))
            .flatten()
    }

    /// No screen lock in the middle of a slideshow.
    fn update_idle_inhibitor(&mut self, qh: &QueueHandle<Self>) {
        let wanted = self.slideshow_running();
        if wanted && self.idle_inhibitor.is_none() {
            let surface = self.window.wl_surface();
            self.idle_inhibitor = self
                .idle_manager
                .as_ref()
                .map(|m| m.create_inhibitor(surface, qh, ()));
        } else if !wanted {
            if let Some(inhibitor) = self.idle_inhibitor.take() {
                inhibitor.destroy();
            }
        }
    }

    fn rotate_cw(&mut self) {
        self.edit_image(vexel_i18n::t("view.status_rot_cw"), |img| {
            img.rotate_90_cw();
            true
        });
    }

    fn rotate_ccw(&mut self) {
        self.edit_image(vexel_i18n::t("view.status_rot_ccw"), |img| {
            img.rotate_90_ccw();
            true
        });
    }

    fn flip_h(&mut self) {
        self.edit_image(vexel_i18n::t("view.status_flip_h"), |img| {
            img.flip_horizontal();
            true
        });
    }

    fn flip_v(&mut self) {
        self.edit_image(vexel_i18n::t("view.status_flip_v"), |img| {
            img.flip_vertical();
            true
        });
    }

    fn reset_edits(&mut self) {
        if self.overwriting() {
            return;
        }
        if let Some(path) = self.images.get(self.index).cloned() {
            self.prefetcher.invalidate(&path);
            self.load_current();
            self.set_status(vexel_i18n::t("view.status_reset"));
        }
    }

    fn save_overwrite(&mut self) {
        if !self.image_ready() {
            return;
        }
        if !self.session.modified() {
            // Encoding the same pixels again would only cost quality.
            self.set_status(vexel_i18n::t("view.status_nothing_to_save"));
            return;
        }
        if self.saver.running().is_some() {
            // One at a time: these edits are written once the running one is done.
            self.after_save.save = true;
            return;
        }
        self.start_save(SaveJob::Overwrite { force: false });
    }

    fn save_copy(&mut self) {
        self.start_save(SaveJob::Copy {
            edited: self.session.modified(),
        });
    }

    fn start_save(&mut self, job: SaveJob) {
        if !self.image_ready() {
            return;
        }
        if let Some(img) = self.session.current.clone() {
            self.saver.start(img, job);
            self.dirty = true;
        }
    }

    fn drain_saver(&mut self) {
        let overwriting = self.overwriting();
        let Some(SaveDone { mut img, result }) = self.saver.poll() else {
            return;
        };
        let overwrite_failed = overwriting && result.is_err();
        match result {
            Ok(Saved::Original(file)) => {
                self.session.mark_saved(&img, file);
                self.bump_img_gen();
                Arc::make_mut(&mut img).file = file;
                self.set_status(vexel_i18n::tf(
                    "view.status_saved",
                    &[("name", &file_name(&img.path))],
                ));
                self.prefetcher.update_cached(img);
            }
            Ok(Saved::Copy(dst)) => {
                self.set_status(vexel_i18n::tf(
                    "view.status_copy_saved",
                    &[("name", &file_name(&dst))],
                ));
                // Into the folder list right after its original.
                if let Some(pos) = self.images.iter().position(|p| *p == img.path) {
                    self.images.insert(pos + 1, dst);
                    if self.index > pos {
                        self.index += 1;
                    }
                }
            }
            Ok(Saved::Clipboard) => self.set_status(vexel_i18n::t("ux.copied_toast")),
            Err(SaveError::Changed) => self.ask(Dialog::ReplaceChanged),
            Err(SaveError::ManyImages) => self.ask(Dialog::CopyInstead),
            Err(SaveError::Failed(msg)) => self.set_status(msg),
        }
        match self
            .after_save
            .next(self.session.modified(), overwrite_failed)
        {
            Some(PendingAction::Save) => self.save_overwrite(),
            Some(action) => self.request(action),
            None => {}
        }
    }

    fn drain_prefetcher(&mut self) {
        for (path, res) in self.prefetcher.drain_ready() {
            let is_current = self.images.get(self.index) == Some(&path);
            if is_current && (self.loading || self.session.current.is_none()) {
                match res {
                    Ok(img) => self.show_image(img),
                    Err(err) => self.show_load_error(err),
                }
            }
        }
    }

    fn update_title(&mut self) {
        let title = if let Some(ref pdf) = self.pdf {
            let fname = file_name(&pdf.path);
            format!("VEXEL View — {fname}")
        } else if self.images.is_empty() {
            "VEXEL View".to_string()
        } else {
            // Also while the image loads or when it could not be read.
            let star = if self.session.modified() { " *" } else { "" };
            format!("VEXEL View — {}{star}", self.current_name())
        };
        if title != self.last_title {
            self.last_title = title.clone();
            self.window.set_title(title);
        }
    }

    fn sync_theme_from_wm(&mut self) {
        if let Some(theme) = fetch_theme_from_wm() {
            if theme.meta.id != self.theme.meta.id
                || theme.typography.ui_font != self.theme.typography.ui_font
                || theme.typography.mono_font != self.theme.typography.mono_font
            {
                self.theme = theme;
                self.theme_generation = self.theme_generation.wrapping_add(1);
                self.dirty = true;
            }
        }
        if let Some(locale_info) = query_wm_locale() {
            if locale_info.active != vexel_i18n::current_locale() {
                vexel_i18n::set_locale(&locale_info.active);
                self.theme_generation = self.theme_generation.wrapping_add(1);
                self.dirty = true;
            }
        }
    }

    fn can_draw_now(&self) -> bool {
        self.frame_pending_since
            .map(|t| t.elapsed() >= Duration::from_millis(33))
            .unwrap_or(true)
    }

    /// `poll()` timeout derived from the next real deadline; -1 (block) when idle.
    /// Decode results, theme changes and Wayland events wake the loop through their fds.
    fn poll_timeout_ms(&self) -> i32 {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut consider = |t: Instant| next = Some(next.map_or(t, |n: Instant| n.min(t)));
        if let Some((_, next_at, _)) = self.held_nav {
            consider(next_at);
        }
        if self.dirty {
            match self.frame_pending_since {
                // Frame-callback fallback in `can_draw_now`.
                Some(since) => consider(since + Duration::from_millis(33)),
                // Drawing failed (no buffer, ...): retry like the old idle poll did.
                // Before the first configure, that event wakes us.
                None if self.configured => consider(now + Duration::from_millis(300)),
                None => {}
            }
        }
        if let Some(t) = self.next_slide_at() {
            consider(t);
        }
        if let Some(until) = self.status_until {
            consider(until);
        }
        if let Some(t) = self.pdf.as_ref().and_then(PdfView::next_deadline) {
            consider(t);
        }
        let mut ms = match next {
            // Round up so we do not wake a millisecond early and spin.
            Some(t) => t
                .saturating_duration_since(now)
                .as_micros()
                .div_ceil(1000)
                .min(i32::MAX as u128) as i32,
            None => -1,
        };
        let mut cap = |c: i32| {
            if ms < 0 || c < ms {
                ms = c;
            }
        };
        if (self.loading || self.saver.running().is_some()) && self.decode_waker.fd().is_none() {
            cap(8);
        }
        if self.key_repeater.is_active() {
            cap(self.key_repeater.poll_timeout_ms(i32::MAX));
        }
        if let Some(c) = self.appearance.max_sleep_ms() {
            cap(c);
        }
        ms
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width == 0 || self.height == 0 || !self.can_draw_now() {
            return;
        }
        let name = self.current_name();
        let status = self.status_text();
        let (phys_w, phys_h) = self.scale.buffer_size(self.width, self.height);
        let scale = self.scale.factor() as f32;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for vexel-view");
            return;
        };

        let needs_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if needs_new {
            self.canvas = Canvas::new(phys_w, phys_h);
            self.renderer.invalidate_canvas_cache();
            self.shm_full_dirty = true;
        }
        let expected_len = (phys_w as usize) * (phys_h as usize) * 4;
        if self.shm_argb.len() != expected_len {
            self.shm_argb.resize(expected_len, 0);
            self.shm_full_dirty = true;
        }

        let modal_rows = if self.settings_modal.open {
            Self::build_settings_rows(&self.app_cfg)
        } else {
            Vec::new()
        };

        let mut damage = RenderDamage::Full;
        if let (Some(canvas), Some(pdf)) = (self.canvas.as_mut(), self.pdf.as_mut()) {
            pdf.sync_window(phys_w, phys_h, self.scale.factor());
            self.pdf_renderer.render(
                canvas,
                &mut self.text_engine,
                &self.theme,
                pdf,
                &self.status_msg,
                scale,
            );
            canvas.write_wl_shm_argb8888(&mut self.shm_argb);
            self.shm_full_dirty = false;
            let copy_len = shm_canvas.len().min(self.shm_argb.len());
            shm_canvas[..copy_len].copy_from_slice(&self.shm_argb[..copy_len]);
        } else if let Some(ref mut canvas) = self.canvas {
            damage = self.renderer.render(
                canvas,
                &mut self.text_engine,
                &self.theme,
                self.session.current.as_deref(),
                self.img_generation,
                self.theme_generation,
                self.error_msg.as_deref(),
                self.loading,
                self.index,
                self.images.len(),
                self.session.modified(),
                self.zoom,
                self.pan_x,
                self.pan_y,
                self.crop_mode,
                self.crop_rect,
                self.show_info,
                &self.exif_tags,
                self.slideshow,
                self.dialog.map(Dialog::question),
                &name,
                &status,
                scale,
            );
            if self.settings_modal.open {
                let title = vexel_i18n::t("ux.view_set_title");
                let subtitle = app_config_display_path("view");
                let reset_lbl = vexel_i18n::t("ux.app_set_reset");
                let done_lbl = vexel_i18n::t("ux.app_set_done");
                self.settings_modal.render(
                    canvas,
                    &mut self.text_engine,
                    phys_w as f32,
                    phys_h as f32,
                    ui_layout_scale(scale),
                    &self.theme,
                    &title,
                    &subtitle,
                    &reset_lbl,
                    &done_lbl,
                    &modal_rows,
                );
                damage = RenderDamage::Full;
            }
            let full_swizzle = self.shm_full_dirty || matches!(damage, RenderDamage::Full);
            if full_swizzle {
                canvas.write_wl_shm_argb8888(&mut self.shm_argb);
                self.shm_full_dirty = false;
                damage = RenderDamage::Full;
            } else if let RenderDamage::Partial(ref dirty_rects) = damage {
                for &(dx, dy, dw, dh) in dirty_rects {
                    canvas.write_wl_shm_argb8888_rect(&mut self.shm_argb, dx, dy, dw, dh);
                }
            }
            let copy_len = shm_canvas.len().min(self.shm_argb.len());
            shm_canvas[..copy_len].copy_from_slice(&self.shm_argb[..copy_len]);
        }

        let surface = self.window.wl_surface();
        self.scale.apply(surface, self.width, self.height);
        match damage {
            RenderDamage::Partial(ref dirty_rects) if !dirty_rects.is_empty() => {
                for &(dx, dy, dw, dh) in dirty_rects {
                    let x0 = dx.clamp(0, phys_w as i32);
                    let y0 = dy.clamp(0, phys_h as i32);
                    let x1 = (dx + dw).clamp(0, phys_w as i32);
                    let y1 = (dy + dh).clamp(0, phys_h as i32);
                    if x1 > x0 && y1 > y0 {
                        surface.damage_buffer(x0, y0, x1 - x0, y1 - y0);
                    }
                }
            }
            _ => {
                surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            }
        }
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach vexel-view buffer");
            return;
        }
        surface.commit();
        self.frame_pending_since = Some(Instant::now());
        self.dirty = false;
    }
}

impl CompositorHandler for ViewApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.on_scale_changed();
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
        self.frame_pending_since = None;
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

impl OutputHandler for ViewApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for ViewApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.request_close_window();
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let was_configured = self.configured;
        let new_w = configure
            .new_size
            .0
            .map(|v| v.get())
            .unwrap_or(self.width)
            .max(480);
        let new_h = configure
            .new_size
            .1
            .map(|v| v.get())
            .unwrap_or(self.height)
            .max(320);
        let changed = new_w != self.width || new_h != self.height || !was_configured;
        self.width = new_w;
        self.height = new_h;
        self.configured = true;
        if changed && self.auto_fit {
            self.fit_to_window();
        }
        self.dirty = true;
        if !was_configured {
            self.draw(qh);
        }
    }
}

impl SeatHandler for ViewApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for ViewApp {
    vexel_ui::follow_keyboard_repeat!(key_repeater);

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
        self.modifiers = Modifiers::default();
        self.held_nav = None;
        self.key_repeater.clear();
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

        if let Some(dialog) = self.dialog {
            self.dialog_key(dialog, event.keysym);
            return;
        }

        if self.pdf.is_some() {
            self.pdf_press_key(&event);
            return;
        }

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

        if ctrl {
            match event.keysym {
                Keysym::s | Keysym::S => {
                    if shift {
                        self.save_copy();
                    } else {
                        self.save_overwrite();
                    }
                    return;
                }
                Keysym::z | Keysym::Z => {
                    self.undo_edit();
                    return;
                }
                Keysym::c | Keysym::C => {
                    self.copy_image_to_clipboard();
                    return;
                }
                Keysym::q | Keysym::Q | Keysym::w | Keysym::W => {
                    self.request_close_window();
                    return;
                }
                _ => {}
            }
        }

        match event.keysym {
            Keysym::Right | Keysym::space | Keysym::Page_Down => self.request_step_image(1),
            Keysym::Left | Keysym::BackSpace | Keysym::Page_Up => self.request_step_image(-1),
            Keysym::Home => {
                if !self.images.is_empty() {
                    self.request_jump_image(0);
                }
            }
            Keysym::End => {
                if !self.images.is_empty() {
                    let last = self.images.len() - 1;
                    self.request_jump_image(last);
                }
            }
            Keysym::F11 => self.toggle_fullscreen(),
            Keysym::r | Keysym::R | Keysym::bracketright => self.rotate_cw(),
            Keysym::l | Keysym::L | Keysym::bracketleft => self.rotate_ccw(),
            Keysym::h | Keysym::H => self.flip_h(),
            Keysym::v | Keysym::V => self.flip_v(),
            Keysym::c | Keysym::C => {
                self.set_crop_mode(!self.crop_mode);
            }
            Keysym::Return | Keysym::KP_Enter if self.crop_mode => {
                self.apply_crop();
            }
            Keysym::i | Keysym::I => {
                self.show_info = !self.show_info;
                self.app_cfg.show_info = self.show_info;
                self.save_app_cfg();
                self.dirty = true;
            }
            Keysym::F5 => self.toggle_slideshow(),
            Keysym::u | Keysym::U => self.reset_edits(),
            Keysym::f | Keysym::F | Keysym::_0 | Keysym::KP_0 => self.fit_to_window(),
            Keysym::_1 | Keysym::KP_1 => self.zoom_to_100(),
            Keysym::plus | Keysym::equal | Keysym::KP_Add => {
                let (cx, cy) = (self.width as f64 * 0.5, self.height as f64 * 0.5);
                self.zoom_at_cursor(1.25, cx, cy);
            }
            Keysym::minus | Keysym::KP_Subtract => {
                let (cx, cy) = (self.width as f64 * 0.5, self.height as f64 * 0.5);
                self.zoom_at_cursor(1.0 / 1.25, cx, cy);
            }
            Keysym::Escape => {
                if self.crop_mode {
                    self.set_crop_mode(false);
                } else if self.slideshow {
                    self.slideshow = false;
                    self.set_status(vexel_i18n::t("view.status_slideshow_stop"));
                } else if self.show_info {
                    self.show_info = false;
                    self.dirty = true;
                } else if self.fullscreen {
                    self.toggle_fullscreen();
                } else {
                    self.request_close_window();
                }
            }
            _ => {}
        }

        let repeatable = matches!(
            event.keysym,
            Keysym::Right
                | Keysym::Left
                | Keysym::space
                | Keysym::BackSpace
                | Keysym::Page_Down
                | Keysym::Page_Up
                | Keysym::plus
                | Keysym::equal
                | Keysym::KP_Add
                | Keysym::minus
                | Keysym::KP_Subtract
        );
        if repeatable && !ctrl {
            let now = Instant::now();
            self.held_nav = Some((event.keysym, now + Duration::from_millis(200), now));
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key_repeater
            .on_release_if(|(code, _, _)| *code == event.raw_code);
        if let Some((sym, _, _)) = self.held_nav {
            if sym == event.keysym {
                self.held_nav = None;
            }
        }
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

impl PointerHandler for ViewApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        if self.pdf.is_some() {
            for event in events {
                self.pdf_pointer_event(event);
            }
            return;
        }
        let bs = self.scale.factor();
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.pointer_pos = event.position;
                    let px_f = (event.position.0 * bs) as f32;
                    let py_f = (event.position.1 * bs) as f32;
                    if self.dialog.is_some() {
                        let next = self.renderer.answer_at(px_f, py_f);
                        if next != self.renderer.hovered_answer {
                            self.renderer.hovered_answer = next;
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        if self.settings_modal.on_pointer_motion(px_f, py_f, ui_s) {
                            self.shm_full_dirty = true;
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(drag) = self.crop_drag {
                        if let (Some((x0, y0, x1, y1)), Some((ix, iy)), Some(img)) = (
                            self.crop_rect,
                            self.screen_to_img_coords(event.position.0, event.position.1),
                            self.session.current.as_deref(),
                        ) {
                            let max_w = img.width as f64;
                            let max_h = img.height as f64;
                            match drag {
                                CropDrag::New => {
                                    self.crop_rect = Some((x0, y0, ix, iy));
                                }
                                CropDrag::Move(lx, ly) => {
                                    let min_x = x0.min(x1);
                                    let min_y = y0.min(y1);
                                    let cw = (x1 - x0).abs();
                                    let ch = (y1 - y0).abs();
                                    let dx = ix - lx;
                                    let dy = iy - ly;
                                    let nx0 = (min_x + dx).clamp(0.0, (max_w - cw).max(0.0));
                                    let ny0 = (min_y + dy).clamp(0.0, (max_h - ch).max(0.0));
                                    self.crop_rect = Some((nx0, ny0, nx0 + cw, ny0 + ch));
                                    self.crop_drag = Some(CropDrag::Move(ix, iy));
                                }
                                CropDrag::Resize(handle) => {
                                    let (mut ax0, mut ay0, mut ax1, mut ay1) =
                                        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
                                    let min_sz = 4.0_f64.min(max_w).min(max_h);
                                    let left_max = (ax1 - min_sz).max(0.0);
                                    let right_min = (ax0 + min_sz).min(max_w);
                                    let top_max = (ay1 - min_sz).max(0.0);
                                    let bot_min = (ay0 + min_sz).min(max_h);
                                    match handle {
                                        0 => {
                                            ax0 = ix.clamp(0.0, left_max);
                                            ay0 = iy.clamp(0.0, top_max);
                                        }
                                        1 => {
                                            ay0 = iy.clamp(0.0, top_max);
                                        }
                                        2 => {
                                            ax1 = ix.clamp(right_min, max_w);
                                            ay0 = iy.clamp(0.0, top_max);
                                        }
                                        3 => {
                                            ax1 = ix.clamp(right_min, max_w);
                                        }
                                        4 => {
                                            ax1 = ix.clamp(right_min, max_w);
                                            ay1 = iy.clamp(bot_min, max_h);
                                        }
                                        5 => {
                                            ay1 = iy.clamp(bot_min, max_h);
                                        }
                                        6 => {
                                            ax0 = ix.clamp(0.0, left_max);
                                            ay1 = iy.clamp(bot_min, max_h);
                                        }
                                        7 => {
                                            ax0 = ix.clamp(0.0, left_max);
                                        }
                                        _ => {}
                                    }
                                    self.crop_rect = Some((ax0, ay0, ax1, ay1));
                                }
                            }
                            self.dirty = true;
                        }
                    } else if self.dragging {
                        let dx = (event.position.0 - self.drag_last_pos.0) * bs;
                        let dy = (event.position.1 - self.drag_last_pos.1) * bs;
                        self.drag_last_pos = event.position;
                        self.pan_x += dx;
                        self.pan_y += dy;
                        self.clamp_pan();
                        self.auto_fit = false;
                        self.dirty = true;
                    } else {
                        let next = self.renderer.hit_test(event.position.0, event.position.1);
                        if next != self.renderer.hovered {
                            self.renderer.hovered = next;
                            self.dirty = true;
                        }
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.dragging = false;
                    if self.settings_modal.open && self.settings_modal.clear_hover() {
                        self.shm_full_dirty = true;
                        self.dirty = true;
                    }
                    if self.renderer.hovered.is_some() || self.renderer.hovered_answer.is_some() {
                        self.renderer.hovered = None;
                        self.renderer.hovered_answer = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    let px_f = (event.position.0 * bs) as f32;
                    let py_f = (event.position.1 * bs) as f32;
                    if self.dialog.is_some() {
                        if let Some(answer) = self.renderer.answer_at(px_f, py_f) {
                            self.answer_dialog(answer);
                        }
                        continue;
                    }
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        let (redraw, action) =
                            self.settings_modal.on_pointer_press(px_f, py_f, ui_s);
                        if let Some(act) = action {
                            self.handle_settings_action(act);
                        } else if redraw {
                            self.shm_full_dirty = true;
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(hit) = self.renderer.hit_test(event.position.0, event.position.1) {
                        match hit {
                            ViewHit::Prev => self.request_step_image(-1),
                            ViewHit::Next => self.request_step_image(1),
                            ViewHit::RotateLeft => self.rotate_ccw(),
                            ViewHit::RotateRight => self.rotate_cw(),
                            ViewHit::FlipH => self.flip_h(),
                            ViewHit::FlipV => self.flip_v(),
                            ViewHit::ToggleCrop => self.set_crop_mode(!self.crop_mode),
                            ViewHit::ApplyCrop => self.apply_crop(),
                            ViewHit::CancelCrop => self.set_crop_mode(false),
                            ViewHit::ToggleInfo => {
                                self.show_info = !self.show_info;
                                self.app_cfg.show_info = self.show_info;
                                self.save_app_cfg();
                                self.dirty = true;
                            }
                            ViewHit::ToggleSlideshow => self.toggle_slideshow(),
                            ViewHit::Fit => self.fit_to_window(),
                            ViewHit::Zoom100 => self.zoom_to_100(),
                            ViewHit::ResetEdits => self.reset_edits(),
                            ViewHit::Save => self.save_overwrite(),
                            ViewHit::SaveCopy => self.save_copy(),
                        }
                        continue;
                    }

                    if self.crop_mode {
                        if let Some(handle_drag) =
                            self.hit_test_crop_handle(event.position.0, event.position.1)
                        {
                            self.crop_drag = Some(handle_drag);
                        } else {
                            let (pw, ph) = self.scale.buffer_size(self.width, self.height);
                            let vp = ViewRenderer::viewport_rect_for(
                                pw as i32,
                                ph as i32,
                                vexel_ui::ui_layout_scale(bs as f32),
                            );
                            if vp.contains(px_f as f64, py_f as f64) {
                                if let Some((ix, iy)) =
                                    self.screen_to_img_coords(event.position.0, event.position.1)
                                {
                                    self.crop_rect = Some((ix, iy, ix, iy));
                                    self.crop_drag = Some(CropDrag::New);
                                    self.dirty = true;
                                }
                            }
                        }
                        continue;
                    }

                    // Double-click in viewport toggles Fit <-> 100% zoom at cursor!
                    let is_dbl = self
                        .last_click
                        .map(|t| t.elapsed() < Duration::from_millis(320))
                        .unwrap_or(false);
                    self.last_click = Some(Instant::now());
                    if is_dbl {
                        if self.auto_fit || (self.zoom - 1.0).abs() > 0.08 {
                            let (px, py) = event.position;
                            let factor = 1.0 / self.zoom;
                            self.zoom_at_cursor(factor, px, py);
                        } else {
                            self.fit_to_window();
                        }
                    } else {
                        self.dragging = true;
                        self.drag_last_pos = event.position;
                    }
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => {
                    if self.settings_modal.on_pointer_release() {
                        self.shm_full_dirty = true;
                        self.dirty = true;
                    }
                    self.dragging = false;
                    if let Some(CropDrag::Resize(_)) | Some(CropDrag::New) = self.crop_drag.take() {
                        if let Some((x0, y0, x1, y1)) = self.crop_rect {
                            self.crop_rect = Some((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)));
                        }
                    } else {
                        self.crop_drag = None;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.settings_modal.open {
                        let px_delta = if vertical.discrete != 0 {
                            (vertical.discrete as f32) * 36.0 * bs as f32
                        } else {
                            (vertical.absolute as f32) * 2.5 * bs as f32
                        };
                        if self.settings_modal.scroll_by(px_delta) {
                            self.shm_full_dirty = true;
                            self.dirty = true;
                        }
                        continue;
                    }
                    // Cursor-anchored smooth mouse-wheel zoom!
                    let dir = if vertical.discrete != 0 {
                        -vertical.discrete as f64
                    } else if vertical.absolute.abs() > 0.01 {
                        -(vertical.absolute / 15.0).clamp(-3.0, 3.0)
                    } else {
                        0.0
                    };
                    if dir.abs() > 0.001 {
                        let factor = 1.18_f64.powf(dir);
                        let (px, py) = self.pointer_pos;
                        self.zoom_at_cursor(factor, px, py);
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for ViewApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(ViewApp);
vexel_ui::delegate_fractional_scale!(ViewApp);

impl vexel_ui::FractionalScaleHandler for ViewApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.on_scale_changed();
    }
}
delegate_output!(ViewApp);
delegate_shm!(ViewApp);
delegate_seat!(ViewApp);
delegate_pointer!(ViewApp);
delegate_keyboard!(ViewApp);
delegate_xdg_shell!(ViewApp);
delegate_xdg_window!(ViewApp);
delegate_registry!(ViewApp);
// Neither object has events.
delegate_noop!(ViewApp: ZwpIdleInhibitManagerV1);
delegate_noop!(ViewApp: ZwpIdleInhibitorV1);

impl ProvidesRegistryState for ViewApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Shrinks an image of `(width, height)` pixels to the available space, however long it is;
/// small ones stay at 100 %.
fn fit_zoom(avail: (f64, f64), img: (u32, u32)) -> f64 {
    let sx = avail.0.max(64.0) / f64::from(img.0.max(1));
    let sy = avail.1.max(64.0) / f64::from(img.1.max(1));
    sx.min(sy).min(1.0)
}

/// Limits for zooming by hand: down to 5 %, or further if the whole image needs it.
fn manual_zoom(zoom: f64, fit: f64) -> f64 {
    zoom.clamp(fit.min(0.05), 32.0)
}

/// When an image that is on screen since `shown` makes room for the next one after `secs`.
/// Not before it was seen: while the current one is `loading`, the previous one still shows.
fn next_slide_at(shown: Instant, secs: u64, loading: bool) -> Option<Instant> {
    (!loading).then(|| shown + Duration::from_secs(secs.clamp(1, 60)))
}

fn fetch_theme_from_wm() -> Option<Theme> {
    let socket = default_socket_path();
    let mut stream = UnixStream::connect(socket).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let payload = serde_json::to_string(&IpcRequest::new(1, IpcMethod::GetTheme)).ok()?;
    writeln!(stream, "{payload}").ok()?;
    stream.flush().ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&line).ok()?;
    serde_json::from_value(resp.result?).ok()
}

fn load_initial_theme() -> Theme {
    if let Some(t) = fetch_theme_from_wm() {
        return t;
    }
    Theme::from_file("themes/catppuccin-frappe.toml").unwrap_or_else(|_| {
        if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
            if let Ok(t) = Theme::from_file(format!("{dir}/catppuccin-frappe.toml")) {
                return t;
            }
        }
        toml::from_str(include_str!("../../../themes/catppuccin-frappe.toml"))
            .expect("embedded fallback theme")
    })
}

fn resolve_initial_target(arg: &str) -> PathBuf {
    if !arg.trim().is_empty() {
        return PathBuf::from(arg);
    }
    if let Ok(home) = std::env::var("HOME") {
        let pics = PathBuf::from(&home).join("Pictures");
        if pics.is_dir() {
            return pics;
        }
        let bilder = PathBuf::from(&home).join("Bilder");
        if bilder.is_dir() {
            return bilder;
        }
        return PathBuf::from(home);
    }
    PathBuf::from(".")
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let cli = Cli::parse();
    let target = resolve_initial_target(&cli.path);
    let pdf_target = target.is_file() && pdf::is_pdf_path(&target);
    let (images, index) = if pdf_target {
        (Vec::new(), 0)
    } else {
        scan_folder_images(&target)
    };

    let conn = Connection::connect_to_env().unwrap_or_else(|e| {
        error!(error = %e, "failed to connect to WAYLAND_DISPLAY");
        std::process::exit(1);
    });
    let (globals, mut event_queue) = registry_queue_init(&conn).unwrap_or_else(|e| {
        error!(error = %e, "failed to initialize Wayland registry");
        std::process::exit(1);
    });
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_initial_theme();
    let init_w: u32 = 1120;
    let init_h: u32 = 720;

    let surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("view.window_title"));
    window.set_app_id("vexel-view");
    window.set_min_size(Some((520, 340)));
    window.commit();

    let pool = SlotPool::new((init_w * init_h * 4 * 4) as usize, &shm)
        .expect("failed to allocate initial wl_shm pool");

    let app_cfg = ViewAppConfig::load();
    let initial_auto_fit = app_cfg.auto_fit;
    let initial_show_info = app_cfg.show_info;

    let decode_waker = waker::Waker::new();
    let mut app = ViewApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,
        window,
        pool,
        width: init_w,
        height: init_h,
        scale,
        configured: false,
        dirty: true,
        exit: false,
        theme,
        app_cfg,
        settings_modal: SettingsModalState::new(),
        images,
        index,
        prefetcher: ImagePrefetcher::spawn(16, {
            let w = decode_waker.clone();
            move || w.wake()
        }),
        decode_waker: decode_waker.clone(),
        session: EditSession::default(),
        loading: false,
        error_msg: None,
        saver: Saver::new({
            let w = decode_waker.clone();
            move || w.wake()
        }),
        after_save: AfterSave::default(),
        dialog: None,
        fullscreen: false,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
        auto_fit: initial_auto_fit,
        crop_mode: false,
        crop_rect: None,
        crop_drag: None,
        show_info: initial_show_info,
        exif_tags: Vec::new(),
        slideshow: false,
        slide_since: Instant::now(),
        idle_manager: globals.bind(&qh, 1..=1, ()).ok(),
        idle_inhibitor: None,
        status_msg: String::new(),
        status_until: None,
        last_title: "VEXEL View".to_string(),
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending_since: None,
        text_engine: TextEngine::new(),
        renderer: ViewRenderer::new(),
        canvas: None,
        shm_argb: Vec::new(),
        shm_full_dirty: true,
        img_generation: 0,
        theme_generation: 0,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        held_nav: None,
        key_repeater: KeyRepeater::desktop_default(),
        zap_dir: 1,
        pdf: None,
        pdf_renderer: PdfRenderer::new(),
        pointer_pos: (init_w as f64 * 0.5, init_h as f64 * 0.5),
        dragging: false,
        drag_last_pos: (0.0, 0.0),
        last_click: None,
    };

    if pdf_target {
        let wake = app.decode_waker.clone();
        app.pdf = Some(PdfView::open(
            target,
            std::sync::Arc::new(move || wake.wake()),
        ));
    } else {
        app.load_current();
    }

    if let Err(err) = event_queue.roundtrip(&mut app) {
        error!(error = %err, "initial Wayland roundtrip failed");
        std::process::exit(1);
    }

    info!(
        images = app.images.len(),
        index = app.index,
        "vexel-view ready (prefetch cache + cursor-anchored zoom + rotate/mirror/save)"
    );

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error");
            break;
        }
        if app.exit {
            break;
        }

        app.decode_waker.drain();
        app.drain_prefetcher();
        app.drain_saver();
        if let Some(pdf) = app.pdf.as_mut() {
            if pdf.poll_events() {
                app.dirty = true;
            }
        }
        app.process_key_repeat();
        app.repeat_search_key();

        if app.next_slide_at().is_some_and(|t| Instant::now() >= t) {
            app.slide_since = Instant::now();
            app.step_image(1);
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_msg.clear();
                app.status_until = None;
                app.dirty = true;
            }
        }

        app.update_idle_inhibitor(&qh);
        app.update_title();
        if let Some(pdf) = app.pdf.as_mut() {
            // Layout before requesting renders, so the first requests already use the
            // real viewport (draw may be held back by a pending frame callback).
            if app.configured {
                let (pw, ph) = app.scale.buffer_size(app.width, app.height);
                pdf.sync_window(pw, ph, app.scale.factor());
            }
            pdf.update_requests(Instant::now());
        }

        if app.appearance.changed() {
            app.sync_theme_from_wm();
        }

        if app.dirty && app.can_draw_now() {
            app.draw(&qh);
        }

        if conn.flush().is_err() || app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let wl_fd = guard.connection_fd().as_raw_fd();
            let mut pfds = [
                libc::pollfd {
                    fd: wl_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.decode_waker.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.appearance.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let poll_ms = app.poll_timeout_ms();
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, poll_ms) };
            let wl = pfds[0].revents;
            if ret > 0 {
                if (wl & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (wl & libc::POLLIN) != 0 {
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

    // A save still running is brought to its end first.
    app.saver.finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slideshow_waits_for_an_image_that_takes_long_to_load() {
        let shown = Instant::now();
        assert_eq!(next_slide_at(shown, 4, true), None);
        let next = shown + Duration::from_secs(4);
        assert_eq!(next_slide_at(shown, 4, false), Some(next));
        assert!(next_slide_at(shown, 0, false) > Some(shown));
    }

    #[test]
    fn very_long_images_fit_into_the_window() {
        // A scrolled screenshot of 1200 x 32768 pixels.
        let fit = fit_zoom((1000.0, 600.0), (1200, 32_768));
        assert!(32_768.0 * fit <= 600.0 + 1e-6, "{fit}");
        // Zooming in and out by hand gets back there and not further.
        assert_eq!(manual_zoom(fit / 1.2, fit), fit);
        assert_eq!(manual_zoom(fit * 1.2, fit), fit * 1.2);

        assert_eq!(fit_zoom((1000.0, 600.0), (32, 32)), 1.0);
        let photo = fit_zoom((1000.0, 600.0), (6000, 4000));
        assert_eq!(manual_zoom(0.001, photo), 0.05);
        assert_eq!(manual_zoom(100.0, photo), 32.0);
    }

    #[test]
    fn queued_save_survives_a_clipboard_failure_and_precedes_close() {
        let queued = || AfterSave {
            save: true,
            leave: Some(PendingAction::Close),
        };
        let mut next = queued();
        assert_eq!(next.next(true, false), Some(PendingAction::Save));
        assert_eq!(next.next(false, false), Some(PendingAction::Close));
        assert_eq!(next.next(false, false), None);
        // A successful original save already includes the queued changes.
        assert_eq!(queued().next(false, false), Some(PendingAction::Close));
        // A failed original save must never retry by itself or close the window.
        let mut next = queued();
        assert_eq!(next.next(true, true), None);
        assert_eq!(next.next(true, false), None);
    }
}
