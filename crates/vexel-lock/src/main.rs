mod auth;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_session_lock, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    session_lock::{
        SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface,
        SessionLockSurfaceConfigure,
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
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{render_theme_wallpaper, Canvas, Color, KeyRepeater, TextAlign, TextEngine, TextStyle};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::auth::{current_hostname, current_username, verify_password, AuthResult};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/slate-carbon.toml");

enum LockSurfaceKind {
    SessionLock(SessionLockSurface),
    Layer(LayerSurface),
}

impl LockSurfaceKind {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::SessionLock(s) => s.wl_surface(),
            Self::Layer(l) => l.wl_surface(),
        }
    }
}

struct LockSurface {
    wl_output: wl_output::WlOutput,
    kind: LockSurfaceKind,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    unlock_btn_rect: Option<(f32, f32, f32, f32)>,
}

struct LockApp {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    session_lock_state: SessionLockState,
    session_lock: Option<SessionLock>,
    layer_shell: Option<LayerShell>,

    surfaces: Vec<LockSurface>,
    theme: Theme,
    username: String,
    hostname: String,
    demo_password: Option<String>,

    password: String,
    checking: bool,
    auth_rx: Option<Receiver<AuthResult>>,
    error_msg: String,
    error_until: Option<Instant>,
    hover_unlock: bool,
    unlocked: bool,

    clock_hm: String,
    clock_date: String,
    last_clock_tick: Instant,

    text_engine: TextEngine,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl LockApp {
    fn mark_all_dirty(&mut self) {
        for s in &mut self.surfaces {
            s.dirty = true;
        }
    }

    fn spawn_surface_for_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<Self>) {
        if self.surfaces.iter().any(|s| s.wl_output == output) {
            return;
        }
        let wl_surface = self.compositor_state.create_surface(qh);
        let kind = if let Some(ref lock) = self.session_lock {
            let surf = lock.create_lock_surface(wl_surface, &output, qh);
            LockSurfaceKind::SessionLock(surf)
        } else if let Some(ref layer_shell) = self.layer_shell {
            let layer = layer_shell.create_layer_surface(
                qh,
                wl_surface,
                Layer::Overlay,
                Some("vexel-lock"),
                Some(&output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.set_size(0, 0);
            layer.commit();
            LockSurfaceKind::Layer(layer)
        } else {
            return;
        };

        let Ok(pool) = SlotPool::new(1920 * 1080 * 4, &self.shm) else {
            warn!("failed to create shm pool for lock surface");
            return;
        };

        self.surfaces.push(LockSurface {
            wl_output: output,
            kind,
            pool,
            width: 1280,
            height: 720,
            configured: false,
            dirty: true,
            canvas: None,
            unlock_btn_rect: None,
        });
    }

    fn submit_password(&mut self) {
        if self.checking {
            return;
        }
        self.checking = true;
        self.error_msg.clear();
        self.error_until = None;
        self.mark_all_dirty();

        let user = self.username.clone();
        let pw = std::mem::take(&mut self.password);
        let demo = self.demo_password.clone();
        let (tx, rx) = mpsc::channel();
        self.auth_rx = Some(rx);

        let _ = thread::Builder::new()
            .name("vexel-lock-auth".into())
            .spawn(move || {
                let res = verify_password(&user, &pw, demo.as_deref());
                let _ = tx.send(res);
            });
    }

    fn render_surface(&mut self, idx: usize) {
        let primary = idx == 0;
        let (w_log, h_log) = {
            let s = &self.surfaces[idx];
            if !s.configured || s.width < 16 || s.height < 16 {
                return;
            }
            (s.width, s.height)
        };

        let phys_w = w_log * BUF_SCALE;
        let phys_h = h_log * BUF_SCALE;
        let scale = BUF_SCALE as f32;

        let need_new = self.surfaces[idx]
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.surfaces[idx].canvas = Canvas::new(phys_w, phys_h);
        }

        let Some(mut canvas) = self.surfaces[idx].canvas.take() else {
            return;
        };

        let w = phys_w as f32;
        let h = phys_h as f32;

        let c_bg = Color::from_hex_or(&self.theme.colors.bg, Color::rgba(14, 17, 23, 255));
        let c_surface =
            Color::from_hex_or(&self.theme.colors.surface, Color::rgba(25, 29, 39, 255));
        let c_border =
            Color::from_hex_or(&self.theme.colors.border, Color::rgba(52, 58, 74, 255));
        let c_accent =
            Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text =
            Color::from_hex_or(&self.theme.colors.text_primary, Color::rgba(238, 242, 248, 255));
        let c_text_sec = Color::from_hex_or(
            &self.theme.colors.text_secondary,
            Color::rgba(162, 172, 192, 255),
        );
        let c_muted =
            Color::from_hex_or(&self.theme.colors.text_muted, Color::rgba(112, 122, 142, 255));
        let c_err = Color::from_hex_or(&self.theme.colors.err, Color::rgba(235, 92, 102, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());

        // Active theme procedural Mockup wallpaper backdrop (dimmed slightly for crisp clock legibility)
        if let Some(wp) = render_theme_wallpaper(
            (w_log / 2).max(160),
            (h_log / 2).max(100),
            &self.theme.meta.id,
            c_bg,
            c_accent,
            0.75,
        ) {
            canvas.draw_rgba_scaled(
                wp.as_rgba_bytes(),
                wp.width(),
                wp.height(),
                0,
                0,
                phys_w as i32,
                phys_h as i32,
            );
            canvas.fill_rect_fast(0, 0, phys_w as i32, phys_h as i32, Color::rgba(6, 9, 14, 96));
        } else {
            canvas.clear(Color::rgba(
                c_bg.r.saturating_sub(6),
                c_bg.g.saturating_sub(6),
                c_bg.b.saturating_sub(4),
                255,
            ));
        }
        canvas.fill_rect_fast(0, 0, phys_w as i32, (4.0 * scale) as i32, c_accent);

        // Big Hero Clock
        let clock_y = h * 0.16;
        self.text_engine.draw_text(
            &mut canvas,
            &self.clock_hm,
            0,
            clock_y as i32,
            phys_w as i32,
            (84.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 68.0 * scale,
                bold: true,
                color: c_text,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.text_engine.draw_text(
            &mut canvas,
            &self.clock_date,
            0,
            (clock_y + 84.0 * scale) as i32,
            phys_w as i32,
            (28.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 17.0 * scale,
                color: c_text_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let mut unlock_btn_rect = None;

        if primary {
            let card_w = (368.0 * scale).min(w - 40.0 * scale);
            let card_h = 252.0 * scale;
            let card_x = (w - card_w) * 0.5;
            let card_y = (clock_y + 136.0 * scale).min(h - card_h - 36.0 * scale);

            canvas.fill_rounded_rect(
                card_x,
                card_y,
                card_w,
                card_h,
                14.0 * scale,
                c_surface.with_alpha(242),
            );
            canvas.stroke_rounded_rect(
                card_x,
                card_y,
                card_w,
                card_h,
                14.0 * scale,
                (1.5 * scale).max(1.0),
                if !self.error_msg.is_empty() {
                    c_err
                } else {
                    c_border
                },
            );

            // Avatar circle with initials
            let av_d = 54.0 * scale;
            let av_x = card_x + (card_w - av_d) * 0.5;
            let av_y = card_y + 20.0 * scale;
            canvas.fill_rounded_rect(av_x, av_y, av_d, av_d, av_d * 0.5, c_accent);

            let initials: String = self
                .username
                .chars()
                .take(2)
                .collect::<String>()
                .to_ascii_uppercase();
            self.text_engine.draw_text(
                &mut canvas,
                &initials,
                av_x as i32,
                av_y as i32,
                av_d as i32,
                av_d as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 20.0 * scale,
                    bold: true,
                    color: c_accent_txt,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // Username @ Hostname
            self.text_engine.draw_text(
                &mut canvas,
                &self.username,
                (card_x + 16.0 * scale) as i32,
                (av_y + av_d + 8.0 * scale) as i32,
                (card_w - 32.0 * scale) as i32,
                (24.0 * scale) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 16.0 * scale,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            self.text_engine.draw_text(
                &mut canvas,
                &format!("{}  ·  VEXEL DE Gesperrt", self.hostname),
                (card_x + 16.0 * scale) as i32,
                (av_y + av_d + 31.0 * scale) as i32,
                (card_w - 32.0 * scale) as i32,
                (18.0 * scale) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * scale,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // Password input box
            let inp_x = card_x + 24.0 * scale;
            let inp_y = card_y + 136.0 * scale;
            let inp_w = card_w - 48.0 * scale;
            let inp_h = 38.0 * scale;
            canvas.fill_rounded_rect(
                inp_x,
                inp_y,
                inp_w,
                inp_h,
                8.0 * scale,
                Color::rgba(0, 0, 0, 88),
            );
            canvas.stroke_rounded_rect(
                inp_x,
                inp_y,
                inp_w,
                inp_h,
                8.0 * scale,
                (1.5 * scale).max(1.0),
                if !self.error_msg.is_empty() {
                    c_err
                } else {
                    c_accent
                },
            );

            let dots = if self.checking {
                "Überprüfe Passwort...".to_string()
            } else if self.password.is_empty() {
                "Passwort eingeben...".to_string()
            } else {
                "•".repeat(self.password.chars().count().min(36))
            };
            self.text_engine.draw_text(
                &mut canvas,
                &dots,
                (inp_x + 12.0 * scale) as i32,
                inp_y as i32,
                (inp_w - 24.0 * scale) as i32,
                inp_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: if self.password.is_empty() || self.checking {
                        13.0 * scale
                    } else {
                        18.0 * scale
                    },
                    color: if self.password.is_empty() || self.checking {
                        c_muted
                    } else {
                        c_text
                    },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // Unlock button
            let btn_y = inp_y + inp_h + 12.0 * scale;
            let btn_h = 34.0 * scale;
            canvas.fill_rounded_rect(
                inp_x,
                btn_y,
                inp_w,
                btn_h,
                8.0 * scale,
                if self.hover_unlock {
                    c_accent
                } else {
                    c_accent.with_alpha(220)
                },
            );
            self.text_engine.draw_text(
                &mut canvas,
                if self.checking { "Prüfe..." } else { "Entsperren (Enter)" },
                inp_x as i32,
                btn_y as i32,
                inp_w as i32,
                btn_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 13.0 * scale,
                    bold: true,
                    color: c_accent_txt,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            unlock_btn_rect = Some((inp_x, btn_y, inp_w, btn_h));

            // Error line below button
            if !self.error_msg.is_empty() {
                self.text_engine.draw_text(
                    &mut canvas,
                    &self.error_msg,
                    (card_x + 14.0 * scale) as i32,
                    (btn_y + btn_h + 6.0 * scale) as i32,
                    (card_w - 28.0 * scale) as i32,
                    (20.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.5 * scale,
                        bold: true,
                        color: c_err,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        } else {
            self.text_engine.draw_text(
                &mut canvas,
                "Bildschirm gesperrt · Bitte am Hauptmonitor entsperren",
                0,
                (h * 0.55) as i32,
                phys_w as i32,
                (26.0 * scale) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 13.0 * scale,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }

        let surf_slot = &mut self.surfaces[idx];
        surf_slot.unlock_btn_rect = unlock_btn_rect;

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = surf_slot.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = surf_slot.kind.wl_surface();
            wl_surf.set_buffer_scale(BUF_SCALE as i32);
            let _ = buffer.attach_to(wl_surf);
            wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            wl_surf.commit();
        }
        surf_slot.canvas = Some(canvas);
        surf_slot.dirty = false;
    }
}

fn query_wm_theme() -> Option<Theme> {
    let sock = default_socket_path();
    let mut stream = UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let line = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{line}").ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    resp.result.and_then(|v| serde_json::from_value(v).ok())
}

fn current_clock_strings() -> (String, String) {
    let mut now: libc::time_t = 0;
    unsafe { libc::time(&mut now) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };

    let hm = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
    let days = [
        "Sonntag",
        "Montag",
        "Dienstag",
        "Mittwoch",
        "Donnerstag",
        "Freitag",
        "Samstag",
    ];
    let months = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    let wday = days.get(tm.tm_wday as usize).copied().unwrap_or("");
    let month = months.get(tm.tm_mon as usize).copied().unwrap_or("");
    let date = format!("{wday}, {}. {month} {}", tm.tm_mday, tm.tm_year + 1900);
    (hm, date)
}

fn parse_demo_password() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--demo-password" {
            return args.next();
        }
        if let Some(v) = arg.strip_prefix("--demo-password=") {
            return Some(v.to_string());
        }
    }
    None
}

impl CompositorHandler for LockApp {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {
        self.mark_all_dirty();
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for LockApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.spawn_surface_for_output(output, qh);
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.surfaces.retain(|s| s.wl_output != output);
    }
}

impl LayerShellHandler for LockApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {}

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(s) = self.surfaces.iter_mut().find(|s| {
            matches!(&s.kind, LockSurfaceKind::Layer(l) if l == layer)
        }) {
            if configure.new_size.0 > 0 {
                s.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                s.height = configure.new_size.1;
            }
            s.configured = true;
            s.dirty = true;
        }
    }
}

impl SessionLockHandler for LockApp {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        info!("ext-session-lock-v1 lock confirmed by compositor");
    }

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        warn!("ext-session-lock-v1 rejected or finished by compositor");
        self.unlocked = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: SessionLockSurface,
        configure: SessionLockSurfaceConfigure,
        _: u32,
    ) {
        if let Some(s) = self.surfaces.iter_mut().find(|s| {
            matches!(&s.kind, LockSurfaceKind::SessionLock(ls) if ls.wl_surface() == surface.wl_surface())
        }) {
            if configure.new_size.0 > 0 {
                s.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                s.height = configure.new_size.1;
            }
            s.configured = true;
            s.dirty = true;
        }
    }
}

impl SeatHandler for LockApp {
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

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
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

impl KeyboardHandler for LockApp {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.key_repeater.clear();
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.checking {
            return;
        }
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => {
                self.key_repeater.clear();
                self.submit_password();
            }
            Keysym::Escape => {
                self.key_repeater.clear();
                self.password.clear();
                self.error_msg.clear();
                self.mark_all_dirty();
            }
            Keysym::BackSpace => {
                if self.password.pop().is_some() {
                    self.mark_all_dirty();
                }
                self.key_repeater.on_press((event.raw_code, event.keysym, None));
            }
            _ => {
                if let Some(txt) = event.utf8.as_deref() {
                    let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.password.push_str(&clean);
                        self.error_msg.clear();
                        self.mark_all_dirty();
                        self.key_repeater.on_press((event.raw_code, event.keysym, Some(clean)));
                    }
                }
            }
        }
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key_repeater.on_release_if(|(code, _, _)| *code == event.raw_code);
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: u32) {}
}

impl PointerHandler for LockApp {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            let px = (ev.position.0 * BUF_SCALE as f64) as f32;
            let py = (ev.position.1 * BUF_SCALE as f64) as f32;
            let over_btn = self
                .surfaces
                .first()
                .and_then(|s| s.unlock_btn_rect)
                .map(|(x, y, w, h)| px >= x && px <= x + w && py >= y && py <= y + h)
                .unwrap_or(false);

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if over_btn != self.hover_unlock {
                        self.hover_unlock = over_btn;
                        self.mark_all_dirty();
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hover_unlock {
                        self.hover_unlock = false;
                        self.mark_all_dirty();
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT && over_btn => {
                    self.submit_password();
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for LockApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(LockApp);
delegate_output!(LockApp);
delegate_session_lock!(LockApp);
delegate_shm!(LockApp);
delegate_seat!(LockApp);
delegate_keyboard!(LockApp);
delegate_pointer!(LockApp);
delegate_layer!(LockApp);
delegate_registry!(LockApp);

impl ProvidesRegistryState for LockApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let demo_password = parse_demo_password();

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
    let session_lock_state = SessionLockState::new(&globals, &qh);
    let session_lock = match session_lock_state.lock(&qh) {
        Ok(lock) => {
            info!("using ext-session-lock-v1 for vexel-lock");
            Some(lock)
        }
        Err(_) => None,
    };
    let layer_shell = if session_lock.is_none() {
        Some(LayerShell::bind(&globals, &qh).expect("neither ext-session-lock-v1 nor zwlr_layer_shell_v1 available"))
    } else {
        None
    };
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });
    let (clock_hm, clock_date) = current_clock_strings();

    let mut app = LockApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        session_lock_state,
        session_lock,
        layer_shell,

        surfaces: Vec::new(),
        theme,
        username: current_username(),
        hostname: current_hostname(),
        demo_password,

        password: String::new(),
        checking: false,
        auth_rx: None,
        error_msg: String::new(),
        error_until: None,
        hover_unlock: false,
        unlocked: false,

        clock_hm,
        clock_date,
        last_clock_tick: Instant::now(),

        text_engine: TextEngine::new(),
        pointer: None,
        keyboard: None,
        key_repeater: KeyRepeater::desktop_default(),
    };

    let _ = event_queue.roundtrip(&mut app);
    let existing_outputs: Vec<wl_output::WlOutput> = app.output_state.outputs().collect();
    for out in existing_outputs {
        app.spawn_surface_for_output(out, &qh);
    }

    info!("vexel-lock active on {} output(s)", app.surfaces.len());

    while !app.unlocked {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }

        if !app.checking {
            if let Some((_, sym, utf8)) = app.key_repeater.poll() {
                if sym == Keysym::BackSpace {
                    if app.password.pop().is_some() {
                        app.mark_all_dirty();
                    }
                } else if let Some(txt) = utf8 {
                    app.password.push_str(&txt);
                    app.error_msg.clear();
                    app.mark_all_dirty();
                }
            }
        }

        // Check async auth result
        if let Some(rx) = &app.auth_rx {
            if let Ok(res) = rx.try_recv() {
                app.checking = false;
                app.auth_rx = None;
                match res {
                    AuthResult::Success => {
                        info!("vexel-lock unlocked successfully");
                        if let Some(lock) = app.session_lock.take() {
                            lock.unlock();
                            let _ = event_queue.roundtrip(&mut app);
                        }
                        app.unlocked = true;
                        break;
                    }
                    AuthResult::Failed(msg) => {
                        app.error_msg = msg;
                        app.error_until = Some(Instant::now() + Duration::from_secs(4));
                        app.mark_all_dirty();
                    }
                }
            }
        }

        if app.last_clock_tick.elapsed() >= Duration::from_secs(1) {
            app.last_clock_tick = Instant::now();
            let (hm, date) = current_clock_strings();
            if hm != app.clock_hm || date != app.clock_date {
                app.clock_hm = hm;
                app.clock_date = date;
                app.mark_all_dirty();
            }
        }

        if let Some(until) = app.error_until {
            if Instant::now() >= until {
                app.error_until = None;
                app.error_msg.clear();
                app.mark_all_dirty();
            }
        }

        for idx in 0..app.surfaces.len() {
            if app.surfaces[idx].dirty && app.surfaces[idx].configured {
                app.render_surface(idx);
            }
        }

        let _ = conn.flush();

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(100);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}
