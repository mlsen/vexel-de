mod loader;
mod ui;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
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
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{Canvas, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::loader::{
    decode_image_file, edited_copy_path, parse_basic_exif, scan_folder_images, DecodedImage,
    ImagePrefetcher,
};
use crate::ui::{ViewHit, ViewRenderer};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;

#[derive(Debug, Parser)]
#[command(name = "vexel-view", about = "VEXEL DE High-Performance Wayland Image Viewer & Quick Editor")]
struct Cli {
    /// Image file or folder to open (defaults to ~/Pictures or current directory)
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
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    images: Vec<PathBuf>,
    index: usize,
    prefetcher: ImagePrefetcher,
    current_img: Option<DecodedImage>,
    loading: bool,
    error_msg: Option<String>,
    modified: bool,

    // Viewport transform in physical buffer pixels relative to viewport origin!
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    auto_fit: bool,
    crop_mode: bool,
    crop_rect: Option<(f64, f64, f64, f64)>,
    crop_dragging: bool,
    show_info: bool,
    exif_tags: Vec<(String, String)>,
    slideshow: bool,
    slideshow_last: Instant,

    status_msg: String,
    status_until: Option<Instant>,
    last_title: String,
    last_theme_poll: Instant,

    text_engine: TextEngine,
    renderer: ViewRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    held_nav: Option<(Keysym, Instant, Instant)>,
    zap_dir: isize,
    pointer_pos: (f64, f64),
    dragging: bool,
    drag_last_pos: (f64, f64),
    last_click: Option<Instant>,
}

impl ViewApp {
    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + Duration::from_secs(4));
        self.dirty = true;
    }

    fn viewport_size_phys(&self) -> (f64, f64) {
        let vp = ViewRenderer::viewport_rect_for(
            (self.width * BUF_SCALE) as i32,
            (self.height * BUF_SCALE) as i32,
            BUF_SCALE as f32,
        );
        (vp.w.max(1) as f64, vp.h.max(1) as f64)
    }

    fn fit_to_window(&mut self) {
        let Some(ref img) = self.current_img else {
            return;
        };
        let (vw, vh) = self.viewport_size_phys();
        let pad = 28.0 * BUF_SCALE as f64;
        let avail_w = (vw - pad).max(64.0);
        let avail_h = (vh - pad).max(64.0);
        let sx = avail_w / img.width.max(1) as f64;
        let sy = avail_h / img.height.max(1) as f64;
        // Never upscale tiny icons above 1.0x on initial fit; shrink huge photos cleanly
        let z = sx.min(sy).clamp(0.05, 1.0);
        self.zoom = z;
        self.pan_x = (vw - img.width as f64 * z) * 0.5;
        self.pan_y = (vh - img.height as f64 * z) * 0.5;
        self.auto_fit = true;
        self.dirty = true;
    }

    fn zoom_to_100(&mut self) {
        let Some(ref img) = self.current_img else {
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
        if self.current_img.is_none() {
            return;
        }
        let vp = ViewRenderer::viewport_rect_for(
            (self.width * BUF_SCALE) as i32,
            (self.height * BUF_SCALE) as i32,
            BUF_SCALE as f32,
        );
        let cx = cursor_logical_x * BUF_SCALE as f64 - vp.x as f64;
        let cy = cursor_logical_y * BUF_SCALE as f64 - vp.y as f64;
        let old_zoom = self.zoom.max(0.02);
        let new_zoom = (old_zoom * factor).clamp(0.05, 32.0);
        if (new_zoom - old_zoom).abs() < 1e-6 {
            return;
        }
        let img_x = (cx - self.pan_x) / old_zoom;
        let img_y = (cy - self.pan_y) / old_zoom;
        self.zoom = new_zoom;
        self.pan_x = cx - img_x * new_zoom;
        self.pan_y = cy - img_y * new_zoom;
        self.auto_fit = false;
        self.dirty = true;
    }

    fn prefetch_neighbors(&mut self) {
        let len = self.images.len();
        if len <= 1 {
            return;
        }
        let dir = if self.zap_dir < 0 { -1isize } else { 1isize };
        let offsets: &[isize] = &[dir, dir * 2, dir * 3, -dir];
        for &off in offsets {
            let idx = ((self.index as isize + off).rem_euclid(len as isize)) as usize;
            let p = self.images[idx].clone();
            self.prefetcher.request_prefetch(&p);
        }
    }

    fn load_current(&mut self, sync_fallback: bool) {
        self.modified = false;
        self.error_msg = None;
        self.crop_mode = false;
        self.crop_rect = None;
        self.crop_dragging = false;
        let Some(path) = self.images.get(self.index).cloned() else {
            self.current_img = None;
            self.exif_tags.clear();
            self.loading = false;
            self.dirty = true;
            return;
        };
        self.exif_tags = parse_basic_exif(&path);

        if let Some(cached) = self.prefetcher.get_cached(&path) {
            self.current_img = Some((*cached).clone());
            self.loading = false;
            self.fit_to_window();
            self.prefetch_neighbors();
            return;
        }

        if sync_fallback {
            match decode_image_file(&path) {
                Ok(img) => {
                    self.prefetcher.update_cached(img.clone());
                    self.current_img = Some(img);
                    self.loading = false;
                    self.fit_to_window();
                }
                Err(err) => {
                    self.current_img = None;
                    self.loading = false;
                    self.error_msg = Some(err);
                    self.dirty = true;
                }
            }
            self.prefetch_neighbors();
        } else {
            self.loading = true;
            self.prefetcher.request_prefetch(&path);
            self.prefetch_neighbors();
            self.dirty = true;
        }
    }

    fn step_image(&mut self, delta: isize) {
        let len = self.images.len();
        if len <= 1 {
            return;
        }
        self.zap_dir = if delta < 0 { -1 } else { 1 };
        let next = ((self.index as isize + delta).rem_euclid(len as isize)) as usize;
        self.index = next;
        self.load_current(false);
    }

    fn process_key_repeat(&mut self, qh: &QueueHandle<Self>) {
        let Some((sym, next_at, _)) = self.held_nav else {
            return;
        };
        let now = Instant::now();
        if now < next_at {
            return;
        }
        self.held_nav = Some((sym, now + Duration::from_millis(45), now));
        match sym {
            Keysym::Right | Keysym::space | Keysym::Page_Down => self.step_image(1),
            Keysym::Left | Keysym::BackSpace | Keysym::Page_Up => self.step_image(-1),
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
        if self.dirty {
            self.draw(qh);
        }
    }

    fn screen_to_img_coords(&self, logical_x: f64, logical_y: f64) -> Option<(f64, f64)> {
        let img = self.current_img.as_ref()?;
        let vp = ViewRenderer::viewport_rect_for(
            (self.width * BUF_SCALE) as i32,
            (self.height * BUF_SCALE) as i32,
            BUF_SCALE as f32,
        );
        let px = logical_x * BUF_SCALE as f64 - vp.x as f64;
        let py = logical_y * BUF_SCALE as f64 - vp.y as f64;
        let ix = ((px - self.pan_x) / self.zoom.max(0.02)).clamp(0.0, img.width as f64);
        let iy = ((py - self.pan_y) / self.zoom.max(0.02)).clamp(0.0, img.height as f64);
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
        let cropped = self
            .current_img
            .as_mut()
            .map(|img| img.crop(cx, cy, cw, ch))
            .unwrap_or(false);
        if cropped {
            self.modified = true;
            self.crop_mode = false;
            self.fit_to_window();
            self.set_status(vexel_i18n::tf(
                "view.status_cropped",
                &[("w", &cw.to_string()), ("h", &ch.to_string())],
            ));
        }
    }

    fn toggle_slideshow(&mut self) {
        if self.images.len() <= 1 {
            self.set_status(vexel_i18n::t("view.status_slideshow_min"));
            return;
        }
        self.slideshow = !self.slideshow;
        self.slideshow_last = Instant::now();
        if self.slideshow {
            self.set_status(vexel_i18n::t("view.status_slideshow_start"));
        } else {
            self.set_status(vexel_i18n::t("view.status_slideshow_pause"));
        }
    }

    fn rotate_cw(&mut self) {
        if let Some(ref mut img) = self.current_img {
            img.rotate_90_cw();
            self.modified = true;
            if self.auto_fit {
                self.fit_to_window();
            } else {
                self.dirty = true;
            }
            self.set_status(vexel_i18n::t("view.status_rot_cw"));
        }
    }

    fn rotate_ccw(&mut self) {
        if let Some(ref mut img) = self.current_img {
            img.rotate_90_ccw();
            self.modified = true;
            if self.auto_fit {
                self.fit_to_window();
            } else {
                self.dirty = true;
            }
            self.set_status(vexel_i18n::t("view.status_rot_ccw"));
        }
    }

    fn flip_h(&mut self) {
        if let Some(ref mut img) = self.current_img {
            img.flip_horizontal();
            self.modified = true;
            self.dirty = true;
            self.set_status(vexel_i18n::t("view.status_flip_h"));
        }
    }

    fn flip_v(&mut self) {
        if let Some(ref mut img) = self.current_img {
            img.flip_vertical();
            self.modified = true;
            self.dirty = true;
            self.set_status(vexel_i18n::t("view.status_flip_v"));
        }
    }

    fn reset_edits(&mut self) {
        if let Some(path) = self.images.get(self.index).cloned() {
            self.prefetcher.invalidate(&path);
            self.load_current(true);
            self.set_status(vexel_i18n::t("view.status_reset"));
        }
    }

    fn save_overwrite(&mut self) {
        let Some(ref mut img) = self.current_img else {
            return;
        };
        let path = img.path.clone();
        match img.save_to(&path) {
            Ok(new_size) => {
                img.file_size = new_size;
                let updated = img.clone();
                self.prefetcher.update_cached(updated);
                self.modified = false;
                let fname = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.set_status(vexel_i18n::tf("view.status_saved", &[("name", &fname)]));
            }
            Err(e) => self.set_status(e),
        }
    }

    fn save_copy(&mut self) {
        let Some(ref img) = self.current_img else {
            return;
        };
        let dst = edited_copy_path(&img.path);
        match img.save_to(&dst) {
            Ok(_) => {
                // Insert new copy into folder list right after current image!
                let insert_pos = (self.index + 1).min(self.images.len());
                self.images.insert(insert_pos, dst.clone());
                let fname = dst
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.set_status(vexel_i18n::tf("view.status_copy_saved", &[("name", &fname)]));
            }
            Err(e) => self.set_status(e),
        }
    }

    fn drain_prefetcher(&mut self) {
        let cur_path = self.images.get(self.index).cloned();
        for (path, res) in self.prefetcher.drain_ready() {
            if cur_path.as_ref() == Some(&path) && (self.loading || self.current_img.is_none()) {
                self.loading = false;
                match res {
                    Ok(img) => {
                        self.current_img = Some((*img).clone());
                        self.error_msg = None;
                        self.fit_to_window();
                        self.prefetch_neighbors();
                    }
                    Err(err) => {
                        self.current_img = None;
                        self.error_msg = Some(err);
                        self.dirty = true;
                    }
                }
            }
        }
    }

    fn update_title(&mut self) {
        let title = if let Some(ref img) = self.current_img {
            let fname = img
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let star = if self.modified { " *" } else { "" };
            format!("VEXEL View — {fname}{star}")
        } else {
            "VEXEL View".to_string()
        };
        if title != self.last_title {
            self.last_title = title.clone();
            self.window.set_title(title);
        }
    }

    fn sync_theme_from_wm(&mut self) {
        if let Some(theme) = fetch_theme_from_wm() {
            if theme.meta.id != self.theme.meta.id {
                self.theme = theme;
                self.dirty = true;
            }
        }
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }
        let phys_w = self.width * BUF_SCALE;
        let phys_h = self.height * BUF_SCALE;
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
        }

        if let Some(ref mut canvas) = self.canvas {
            self.renderer.render(
                canvas,
                &mut self.text_engine,
                &self.theme,
                self.current_img.as_ref(),
                self.error_msg.as_deref(),
                self.loading,
                self.index,
                self.images.len(),
                self.modified,
                self.zoom,
                self.pan_x,
                self.pan_y,
                self.crop_mode,
                self.crop_rect,
                self.show_info,
                &self.exif_tags,
                self.slideshow,
                &self.status_msg,
                BUF_SCALE as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = self.window.wl_surface();
        surface.set_buffer_scale(BUF_SCALE as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach vexel-view buffer");
            return;
        }
        surface.commit();
        self.dirty = false;
    }
}

impl CompositorHandler for ViewApp {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        if self.dirty {
            self.draw(qh);
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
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
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let new_w = configure.new_size.0.map(|v| v.get()).unwrap_or(self.width).max(480);
        let new_h = configure.new_size.1.map(|v| v.get()).unwrap_or(self.height).max(320);
        let changed = new_w != self.width || new_h != self.height || !self.configured;
        self.width = new_w;
        self.height = new_h;
        self.configured = true;
        if changed && self.auto_fit {
            self.fit_to_window();
        }
        self.dirty = true;
        self.draw(qh);
    }
}

impl SeatHandler for ViewApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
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
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.modifiers = Modifiers::default();
        self.held_nav = None;
    }

    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;

        if ctrl {
            match event.keysym {
                Keysym::s | Keysym::S => {
                    if shift {
                        self.save_copy();
                    } else {
                        self.save_overwrite();
                    }
                    self.draw(qh);
                    return;
                }
                Keysym::q | Keysym::Q | Keysym::w | Keysym::W => {
                    self.exit = true;
                    return;
                }
                _ => {}
            }
        }

        match event.keysym {
            Keysym::Right | Keysym::space | Keysym::Page_Down => self.step_image(1),
            Keysym::Left | Keysym::BackSpace | Keysym::Page_Up => self.step_image(-1),
            Keysym::Home => {
                if !self.images.is_empty() {
                    self.index = 0;
                    self.load_current(false);
                }
            }
            Keysym::End => {
                if !self.images.is_empty() {
                    self.index = self.images.len() - 1;
                    self.load_current(false);
                }
            }
            Keysym::r | Keysym::R | Keysym::bracketright => self.rotate_cw(),
            Keysym::l | Keysym::L | Keysym::bracketleft => self.rotate_ccw(),
            Keysym::h | Keysym::H => self.flip_h(),
            Keysym::v | Keysym::V => self.flip_v(),
            Keysym::c | Keysym::C => {
                self.crop_mode = !self.crop_mode;
                self.crop_rect = None;
                self.crop_dragging = false;
                self.dirty = true;
            }
            Keysym::Return | Keysym::KP_Enter if self.crop_mode => {
                self.apply_crop();
            }
            Keysym::i | Keysym::I => {
                self.show_info = !self.show_info;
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
                    self.crop_mode = false;
                    self.crop_rect = None;
                    self.crop_dragging = false;
                    self.dirty = true;
                } else if self.slideshow {
                    self.slideshow = false;
                    self.set_status(vexel_i18n::t("view.status_slideshow_stop"));
                } else if self.show_info {
                    self.show_info = false;
                    self.dirty = true;
                } else {
                    self.exit = true;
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

        if self.dirty {
            self.draw(qh);
        }
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if let Some((sym, _, _)) = self.held_nav {
            if sym == event.keysym {
                self.held_nav = None;
            }
        }
    }

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for ViewApp {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.pointer_pos = event.position;
                    if self.crop_dragging {
                        if let (Some((x0, y0, _, _)), Some((ix, iy))) = (
                            self.crop_rect,
                            self.screen_to_img_coords(event.position.0, event.position.1),
                        ) {
                            self.crop_rect = Some((x0, y0, ix, iy));
                            self.dirty = true;
                        }
                    } else if self.dragging {
                        let dx = (event.position.0 - self.drag_last_pos.0) * BUF_SCALE as f64;
                        let dy = (event.position.1 - self.drag_last_pos.1) * BUF_SCALE as f64;
                        self.drag_last_pos = event.position;
                        self.pan_x += dx;
                        self.pan_y += dy;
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
                    if self.renderer.hovered.is_some() {
                        self.renderer.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button: BTN_LEFT, .. } => {
                    if let Some(hit) = self.renderer.hit_test(event.position.0, event.position.1) {
                        match hit {
                            ViewHit::Prev => self.step_image(-1),
                            ViewHit::Next => self.step_image(1),
                            ViewHit::RotateLeft => self.rotate_ccw(),
                            ViewHit::RotateRight => self.rotate_cw(),
                            ViewHit::FlipH => self.flip_h(),
                            ViewHit::FlipV => self.flip_v(),
                            ViewHit::ToggleCrop => {
                                self.crop_mode = !self.crop_mode;
                                self.crop_rect = None;
                                self.crop_dragging = false;
                                self.dirty = true;
                            }
                            ViewHit::ToggleInfo => {
                                self.show_info = !self.show_info;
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
                        if let Some((ix, iy)) =
                            self.screen_to_img_coords(event.position.0, event.position.1)
                        {
                            self.crop_rect = Some((ix, iy, ix, iy));
                            self.crop_dragging = true;
                            self.dirty = true;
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
                            let factor = 1.0 / self.zoom.max(0.05);
                            self.zoom_at_cursor(factor, px, py);
                        } else {
                            self.fit_to_window();
                        }
                    } else {
                        self.dragging = true;
                        self.drag_last_pos = event.position;
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } => {
                    self.dragging = false;
                    self.crop_dragging = false;
                }
                PointerEventKind::Axis { vertical, .. } => {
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

        if self.dirty {
            self.draw(qh);
        }
    }
}

impl ShmHandler for ViewApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(ViewApp);
delegate_output!(ViewApp);
delegate_shm!(ViewApp);
delegate_seat!(ViewApp);
delegate_pointer!(ViewApp);
delegate_keyboard!(ViewApp);
delegate_xdg_shell!(ViewApp);
delegate_xdg_window!(ViewApp);
delegate_registry!(ViewApp);

impl ProvidesRegistryState for ViewApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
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
    Theme::from_file("themes/slate-carbon.toml").unwrap_or_else(|_| {
        if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
            if let Ok(t) = Theme::from_file(format!("{dir}/slate-carbon.toml")) {
                return t;
            }
        }
        toml::from_str(include_str!("../../../themes/slate-carbon.toml"))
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
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let cli = Cli::parse();
    let target = resolve_initial_target(&cli.path);
    let (images, index) = scan_folder_images(&target);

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
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("view.window_title"));
    window.set_app_id("vexel-view");
    window.set_min_size(Some((520, 340)));
    window.commit();

    let pool = SlotPool::new((init_w * init_h * 4 * 4) as usize, &shm)
        .expect("failed to allocate initial wl_shm pool");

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
        configured: false,
        dirty: true,
        exit: false,
        theme,
        images,
        index,
        prefetcher: ImagePrefetcher::spawn(16),
        current_img: None,
        loading: false,
        error_msg: None,
        modified: false,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
        auto_fit: true,
        crop_mode: false,
        crop_rect: None,
        crop_dragging: false,
        show_info: false,
        exif_tags: Vec::new(),
        slideshow: false,
        slideshow_last: Instant::now(),
        status_msg: String::new(),
        status_until: None,
        last_title: "VEXEL View".to_string(),
        last_theme_poll: Instant::now(),
        text_engine: TextEngine::new(),
        renderer: ViewRenderer::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        held_nav: None,
        zap_dir: 1,
        pointer_pos: (init_w as f64 * 0.5, init_h as f64 * 0.5),
        dragging: false,
        drag_last_pos: (0.0, 0.0),
        last_click: None,
    };

    app.load_current(true);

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

        app.drain_prefetcher();
        app.process_key_repeat(&qh);

        if app.slideshow && app.slideshow_last.elapsed() >= Duration::from_millis(3500) {
            app.slideshow_last = Instant::now();
            app.step_image(1);
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_msg.clear();
                app.status_until = None;
                app.dirty = true;
            }
        }

        app.update_title();

        if app.last_theme_poll.elapsed() >= Duration::from_millis(800) {
            app.last_theme_poll = Instant::now();
            app.sync_theme_from_wm();
        }

        if app.dirty {
            app.draw(&qh);
        }

        if conn.flush().is_err() || app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_ms = if app.held_nav.is_some() || app.loading { 14 } else { 100 };
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                if guard.read().is_err() {
                    break;
                }
            } else {
                drop(guard);
            }
        }
    }
}
