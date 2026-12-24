mod auth;
mod pam;
mod throttle;
mod tz;
mod waker;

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
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{Appearance, IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{
    draw_spinner, render_theme_wallpaper, Canvas, Color, InputKey, KeyRepeater, TextAlign,
    TextEngine, TextInput, TextInputEvent, TextStyle, UiRect,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::auth::{
    authenticate, current_hostname, current_username, AuthEvent, AuthResult, FingerprintEvent,
    FingerprintVerifier,
};

const BTN_LEFT: u32 = 0x110;
/// Frame interval of the busy spinner while PAM checks the password.
const BUSY_FRAME: Duration = Duration::from_millis(100);
/// Frame interval of the error shake animation.
const SHAKE_FRAME: Duration = Duration::from_millis(16);
/// A password left in the field (typed, then walked away) is wiped after this time
/// without input, and a revealed field is masked again.
const IDLE_CLEAR: Duration = Duration::from_secs(60);
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");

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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    /// Only the busy spinner advanced: repaint, but damage just `spinner_rect`.
    spinner_tick: bool,
    /// Physical rect of the password field while the busy spinner is shown.
    spinner_rect: Option<(i32, i32, i32, i32)>,
    canvas: Option<Canvas>,
    wallpaper_cache: Option<Canvas>,
    unlock_btn_rect: Option<(f32, f32, f32, f32)>,
    eye_btn_rect: Option<UiRect>,
    layout_btn_rect: Option<UiRect>,
}

/// See [`AuthEvent::Prompt`].
struct AuthPrompt {
    text: String,
    reply: mpsc::Sender<String>,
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
    fractional_scaling: vexel_ui::FractionalScaling,

    surfaces: Vec<LockSurface>,
    active_surface_idx: usize,
    theme: Theme,
    username: String,
    hostname: String,
    demo_password: Option<String>,

    password_input: TextInput,
    modifiers: Modifiers,
    last_layout_group: u32,
    kb_layout_short: String,
    battery_label: Option<String>,
    checking: bool,
    checking_since: Option<Instant>,
    /// Last busy-spinner frame while PAM is checking (throttled to `BUSY_FRAME`).
    last_busy_frame: Instant,
    auth_rx: Option<Receiver<AuthEvent>>,
    /// A further question from the PAM stack (one-time code, PIN) waiting for an answer.
    auth_prompt: Option<AuthPrompt>,
    /// Text a PAM module wants shown during the running attempt.
    auth_info: String,
    fprint_rx: Option<Receiver<FingerprintEvent>>,
    fprint: Option<FingerprintVerifier>,
    fprint_hint: String,
    error_msg: String,
    error_until: Option<Instant>,
    error_shake_start: Option<Instant>,
    hover_unlock: bool,
    hover_layout: bool,
    unlocked: bool,
    /// Slows down repeated wrong passwords (see `throttle.rs`).
    throttle: throttle::Throttle,
    /// Countdown value last drawn, to repaint when it changes.
    throttle_shown: Option<u64>,
    /// Last key press, for [`IDLE_CLEAR`].
    last_input: Instant,

    clock_hm: String,
    clock_date: String,
    /// Wall-clock second (Unix time) of the next clock-minute refresh.
    clock_next_minute: i64,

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

    /// Advances the busy spinner on the primary surface (partial damage, see `spinner_tick`).
    fn tick_primary_spinner(&mut self) {
        let idx = self
            .active_surface_idx
            .min(self.surfaces.len().saturating_sub(1));
        if let Some(s) = self.surfaces.get_mut(idx) {
            s.spinner_tick = true;
        }
    }

    fn mark_primary_dirty(&mut self) {
        let idx = self
            .active_surface_idx
            .min(self.surfaces.len().saturating_sub(1));
        if let Some(s) = self.surfaces.get_mut(idx) {
            s.dirty = true;
        }
    }

    /// `poll()` timeout derived from the next real deadline; -1 (block) when idle.
    /// Wayland input, worker results (eventfd) and the clock minute (timerfd) wake the
    /// loop through their fds.
    fn poll_timeout_ms(&self, has_clock_timer: bool) -> i32 {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut consider = |t: Instant| next = Some(next.map_or(t, |n: Instant| n.min(t)));
        if self.error_shake_start.is_some() {
            // Shake animation: ~60 fps until it has settled.
            consider(now + SHAKE_FRAME);
        }
        if self.checking {
            consider(self.last_busy_frame + BUSY_FRAME);
        }
        if let Some(until) = self.error_until {
            consider(until);
        }
        if let Some(tick) = self.throttle.next_tick(now) {
            consider(tick);
        }
        if self.has_stale_input_candidate() {
            consider(self.last_input + IDLE_CLEAR);
        }
        if !has_clock_timer {
            let secs = (self.clock_next_minute - unix_now()).max(0) as u64;
            consider(now + Duration::from_secs(secs));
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
        if !self.checking && self.key_repeater.is_active() {
            cap(self.key_repeater.poll_timeout_ms(i32::MAX));
        }
        if waker::fd().is_none() && (self.checking || self.fprint.is_some()) {
            // No eventfd: worker results can only be noticed by polling.
            cap(BUSY_FRAME.as_millis() as i32);
        }
        ms
    }

    /// Something in the password field that [`IDLE_CLEAR`] has to wipe or mask again.
    fn has_stale_input_candidate(&self) -> bool {
        !self.checking
            && (!self.password_input.is_empty()
                || self.password_input.revealed
                || self.auth_prompt.is_some())
    }

    /// Wipes a password nobody finished typing, so that it cannot be revealed (eye button)
    /// by whoever walks up to the locked screen later.
    fn clear_stale_input(&mut self) {
        if self.has_stale_input_candidate() && self.last_input.elapsed() >= IDLE_CLEAR {
            self.key_repeater.clear();
            self.password_input.clear();
            self.password_input.revealed = false;
            // A half-finished second factor is abandoned too: back to the password.
            self.withdraw_auth_prompt();
            self.mark_primary_dirty();
        }
    }

    /// Shows a further question from the PAM stack in place of the password field.
    fn show_auth_prompt(&mut self, text: String, echo: bool, reply: mpsc::Sender<String>) {
        self.checking = false;
        self.checking_since = None;
        self.key_repeater.clear();
        self.password_input.clear();
        self.password_input.revealed = false;
        self.password_input.masked = !echo;
        let text = text.trim().trim_end_matches(':').trim_end().to_string();
        self.auth_prompt = Some(AuthPrompt { text, reply });
        self.last_input = Instant::now();
        self.mark_primary_dirty();
    }

    /// Gives up on a pending question; the worker then ends the attempt as cancelled.
    fn withdraw_auth_prompt(&mut self) {
        if self.auth_prompt.take().is_some() {
            self.password_input.clear();
            self.password_input.masked = true;
            self.password_input.revealed = false;
            // Until the worker reports back, no new attempt can start.
            self.checking = true;
            self.checking_since = Some(Instant::now());
        }
    }

    /// The attempt is over: the field takes a password again.
    fn end_auth_attempt(&mut self) {
        self.checking = false;
        self.checking_since = None;
        self.auth_rx = None;
        self.auth_prompt = None;
        self.auth_info.clear();
        self.password_input.masked = true;
    }

    fn switch_kb_layout(&mut self) {
        if let Some(short) = switch_wm_keyboard_layout() {
            self.kb_layout_short = short;
            self.mark_primary_dirty();
        }
    }

    fn spawn_surface_for_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<Self>) {
        if self.surfaces.iter().any(|s| s.wl_output == output) {
            return;
        }
        let wl_surface = self.compositor_state.create_surface(qh);
        let mut scale = self.fractional_scaling.surface(&wl_surface, qh);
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

        if let Some(info) = self.output_state.info(&output) {
            scale.set_integer_scale(info.scale_factor);
        }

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
            scale,
            configured: false,
            dirty: true,
            spinner_tick: false,
            spinner_rect: None,
            canvas: None,
            wallpaper_cache: None,
            unlock_btn_rect: None,
            eye_btn_rect: None,
            layout_btn_rect: None,
        });
    }

    fn submit_password(&mut self) {
        // Enter on an empty field (e.g. the key press that woke the display) is not an
        // attempt: no helper run, no error, no strike against the throttle.
        if self.checking {
            return;
        }
        if let Some(prompt) = self.auth_prompt.take() {
            // Answer to a further question of the running attempt (may be empty).
            let mut answer = self.password_input.text().to_string();
            self.password_input.clear();
            self.password_input.masked = true;
            self.password_input.revealed = false;
            self.checking = true;
            self.checking_since = Some(Instant::now());
            self.auth_info.clear();
            if let Err(mpsc::SendError(mut unsent)) = prompt.reply.send(std::mem::take(&mut answer))
            {
                unsafe {
                    for b in unsent.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
            }
            self.mark_primary_dirty();
            return;
        }
        if self.auth_rx.is_some() || self.password_input.is_empty() {
            return;
        }
        if self.throttle.remaining_secs(Instant::now()).is_some() {
            // Still blocked: keep the typed password, the countdown is on screen.
            self.error_shake_start = Some(Instant::now());
            self.mark_primary_dirty();
            return;
        }
        self.checking = true;
        self.checking_since = Some(Instant::now());
        self.error_msg.clear();
        self.error_until = None;
        self.mark_primary_dirty();

        let user = self.username.clone();
        let mut pw = self.password_input.text().to_string();
        self.password_input.clear();
        let demo = self.demo_password.clone();
        let (tx, rx) = waker::channel();
        self.auth_rx = Some(rx);

        if let Err(err) = thread::Builder::new()
            .name("vexel-lock-auth".into())
            .spawn(move || {
                let res = authenticate(&user, &pw, demo.as_deref(), &tx);
                // Zeroize password heap buffer immediately after auth check
                unsafe {
                    for b in pw.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                drop(pw);
                let _ = tx.send(AuthEvent::Done(res));
            })
        {
            self.checking = false;
            self.checking_since = None;
            self.auth_rx = None;
            self.error_msg = format!("Authentication worker error: {err}");
            self.error_until = Some(Instant::now() + Duration::from_secs(4));
            self.mark_primary_dirty();
        }
    }

    fn render_surface(&mut self, idx: usize) {
        let primary = idx
            == self
                .active_surface_idx
                .min(self.surfaces.len().saturating_sub(1));
        let (w_log, h_log, phys_w, phys_h, factor) = {
            let s = &self.surfaces[idx];
            if !s.configured || s.width < 16 || s.height < 16 {
                return;
            }
            let (pw, ph) = s.scale.buffer_size(s.width, s.height);
            (s.width, s.height, pw, ph, s.scale.factor())
        };

        let scale = vexel_ui::ui_layout_scale(factor as f32);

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
        let c_border = Color::from_hex_or(&self.theme.colors.border, Color::rgba(52, 58, 74, 255));
        let c_accent =
            Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(
            &self.theme.colors.text_primary,
            Color::rgba(238, 242, 248, 255),
        );
        let c_text_sec = Color::from_hex_or(
            &self.theme.colors.text_secondary,
            Color::rgba(162, 172, 192, 255),
        );
        let c_muted = Color::from_hex_or(
            &self.theme.colors.text_muted,
            Color::rgba(112, 122, 142, 255),
        );
        let c_err = Color::from_hex_or(&self.theme.colors.err, Color::rgba(235, 92, 102, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());

        // Cached pre-rendered dimmed wallpaper per LockSurface (eliminates per-keystroke re-raster!)
        let wp_stale = self.surfaces[idx]
            .wallpaper_cache
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if wp_stale {
            if let Some(background) =
                render_background(&self.theme, (w_log, h_log), (phys_w, phys_h))
            {
                self.surfaces[idx].wallpaper_cache = Some(background);
            }
        }
        // A cache of another size (its re-render above failed) must not reach
        // `copy_from_slice`: a panic here would leave the session locked for good.
        let wp_cached = self.surfaces[idx]
            .wallpaper_cache
            .as_ref()
            .filter(|c| c.width() == phys_w && c.height() == phys_h);
        if let Some(wp_cached) = wp_cached {
            canvas
                .as_rgba_bytes_mut()
                .copy_from_slice(wp_cached.as_rgba_bytes());
        } else {
            canvas.clear(c_bg);
        }
        canvas.fill_rect_fast(0, 0, phys_w as i32, (4.0 * scale) as i32, c_accent);

        // Top-right status pills: Battery (if present) + clickable Keyboard Layout switcher
        let mut layout_btn_rect = None;
        if primary {
            let pill_h = 26.0 * scale;
            let pill_y = 18.0 * scale;
            let mut right_x = w - 20.0 * scale;

            let kb_w = 54.0 * scale;
            let kb_x = right_x - kb_w;
            canvas.fill_rounded_rect(
                kb_x,
                pill_y,
                kb_w,
                pill_h,
                6.0 * scale,
                if self.hover_layout {
                    c_accent.with_alpha(90)
                } else {
                    c_surface.with_alpha(210)
                },
            );
            canvas.stroke_rounded_rect(
                kb_x,
                pill_y,
                kb_w,
                pill_h,
                6.0 * scale,
                1.0 * scale,
                c_border,
            );
            self.text_engine.draw_text(
                &mut canvas,
                &self.kb_layout_short,
                kb_x as i32,
                pill_y as i32,
                kb_w as i32,
                pill_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * scale,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Center,
                },
            );
            layout_btn_rect = Some(UiRect::new(kb_x, pill_y, kb_w, pill_h));
            right_x = kb_x - 8.0 * scale;

            if let Some(ref bat) = self.battery_label {
                let bat_w = 72.0 * scale;
                let bat_x = right_x - bat_w;
                canvas.fill_rounded_rect(
                    bat_x,
                    pill_y,
                    bat_w,
                    pill_h,
                    6.0 * scale,
                    c_surface.with_alpha(210),
                );
                canvas.stroke_rounded_rect(
                    bat_x,
                    pill_y,
                    bat_w,
                    pill_h,
                    6.0 * scale,
                    1.0 * scale,
                    c_border,
                );
                self.text_engine.draw_text(
                    &mut canvas,
                    bat,
                    bat_x as i32,
                    pill_y as i32,
                    bat_w as i32,
                    pill_h as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * scale,
                        bold: true,
                        color: c_text_sec,
                        align: TextAlign::Center,
                    },
                );
            }
        }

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
        let mut eye_btn_rect = None;
        let mut spinner_rect = None;

        if primary {
            let shake_dx = self
                .error_shake_start
                .map(|st| {
                    let t = st.elapsed().as_secs_f32();
                    if t < 0.34 {
                        let decay = 1.0 - (t / 0.34);
                        (t * 42.0).sin() * 12.0 * decay * scale
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);

            let card_w = (378.0 * scale).min(w - 40.0 * scale);
            let card_h = 264.0 * scale;
            let card_x = (w - card_w) * 0.5 + shake_dx;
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
                &vexel_i18n::tf("lock.locked_subtitle", &[("host", &self.hostname)]),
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

            let inp_x = card_x + 24.0 * scale;
            let inp_y = card_y + 136.0 * scale;
            let inp_w = card_w - 48.0 * scale;
            let inp_h = 38.0 * scale;

            if self.checking {
                spinner_rect = Some((
                    inp_x.floor() as i32 - 2,
                    inp_y.floor() as i32 - 2,
                    inp_w.ceil() as i32 + 4,
                    inp_h.ceil() as i32 + 4,
                ));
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
                    c_border,
                );
                let elapsed = self
                    .checking_since
                    .map(|t| t.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                draw_spinner(
                    &mut canvas,
                    inp_x + 22.0 * scale,
                    inp_y + inp_h * 0.5,
                    8.0 * scale,
                    2.2 * scale,
                    elapsed,
                    c_accent,
                );
                let chk = vexel_i18n::t("lock.checking_password");
                self.text_engine.draw_text(
                    &mut canvas,
                    &chk,
                    (inp_x + 38.0 * scale) as i32,
                    inp_y as i32,
                    (inp_w - 48.0 * scale) as i32,
                    inp_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 13.0 * scale,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            } else {
                let placeholder = match &self.auth_prompt {
                    Some(prompt) if !prompt.text.is_empty() => prompt.text.clone(),
                    _ => vexel_i18n::t("lock.password_placeholder"),
                };
                let caps_str = vexel_i18n::t("ux.caps_lock");
                let caps_opt = if self.modifiers.caps_lock {
                    Some(caps_str.as_str())
                } else {
                    None
                };
                let draw_res = self.password_input.render(
                    &mut canvas,
                    &mut self.text_engine,
                    inp_x,
                    inp_y,
                    inp_w,
                    inp_h,
                    scale,
                    &self.theme,
                    &placeholder,
                    14.0 * scale,
                    caps_opt,
                );
                if !self.error_msg.is_empty() {
                    canvas.stroke_rounded_rect(
                        inp_x,
                        inp_y,
                        inp_w,
                        inp_h,
                        (5.0 * scale).min(inp_h * 0.35),
                        1.5 * scale,
                        c_err,
                    );
                }
                eye_btn_rect = draw_res.action_rect;
            }

            // Unlock button (visually disabled while checking or throttled)
            let throttle_msg = self
                .throttle
                .remaining_secs(Instant::now())
                .map(|secs| vexel_i18n::tf("lock.retry_in", &[("secs", &secs.to_string())]));
            let btn_disabled = self.checking || throttle_msg.is_some();
            let btn_y = inp_y + inp_h + 12.0 * scale;
            let btn_h = 34.0 * scale;
            let btn_bg = if btn_disabled {
                c_border
            } else if self.hover_unlock {
                c_accent
            } else {
                c_accent.with_alpha(220)
            };
            canvas.fill_rounded_rect(inp_x, btn_y, inp_w, btn_h, 8.0 * scale, btn_bg);
            let unlock_lbl = if self.checking {
                vexel_i18n::t("lock.checking_btn")
            } else {
                vexel_i18n::t("lock.unlock_btn")
            };
            self.text_engine.draw_text(
                &mut canvas,
                &unlock_lbl,
                inp_x as i32,
                btn_y as i32,
                inp_w as i32,
                btn_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 13.0 * scale,
                    bold: true,
                    color: if btn_disabled { c_muted } else { c_accent_txt },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            unlock_btn_rect = Some((inp_x, btn_y, inp_w, btn_h));

            // Throttle countdown, error or biometric status line below button
            let err_line = throttle_msg
                .as_deref()
                .or(Some(self.error_msg.as_str()).filter(|m| !m.is_empty()));
            if let Some(err_line) = err_line {
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    err_line,
                    (card_x + 14.0 * scale) as i32,
                    (btn_y + btn_h + 8.0 * scale) as i32,
                    (card_w - 28.0 * scale) as i32,
                    (22.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.5 * scale,
                        bold: true,
                        color: c_err,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            } else if !self.auth_info.is_empty() || !self.fprint_hint.is_empty() {
                // A message from the running PAM attempt outranks the fingerprint hint.
                let hint = if self.auth_info.is_empty() {
                    &self.fprint_hint
                } else {
                    &self.auth_info
                };
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    hint,
                    (card_x + 14.0 * scale) as i32,
                    (btn_y + btn_h + 8.0 * scale) as i32,
                    (card_w - 28.0 * scale) as i32,
                    (22.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.0 * scale,
                        bold: false,
                        color: c_muted,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        } else {
            let sec_lbl = vexel_i18n::t("lock.secondary_monitor");
            self.text_engine.draw_text(
                &mut canvas,
                &sec_lbl,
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
        let spinner_only = surf_slot.spinner_tick && !surf_slot.dirty;
        let damage = spinner_rect
            .filter(|_| spinner_only && surf_slot.spinner_rect == spinner_rect)
            .unwrap_or((0, 0, phys_w as i32, phys_h as i32));
        surf_slot.spinner_rect = spinner_rect;
        surf_slot.unlock_btn_rect = unlock_btn_rect;
        surf_slot.eye_btn_rect = eye_btn_rect;
        surf_slot.layout_btn_rect = layout_btn_rect;

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = surf_slot.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = surf_slot.kind.wl_surface();
            surf_slot.scale.apply(wl_surf, w_log, h_log);
            let _ = buffer.attach_to(wl_surf);
            wl_surf.damage_buffer(damage.0, damage.1, damage.2, damage.3);
            wl_surf.commit();
        }
        surf_slot.canvas = Some(canvas);
        surf_slot.dirty = false;
        surf_slot.spinner_tick = false;
    }
}

/// The wallpaper with a veil over it, so that the clock and the date stand out: a dark one
/// under the light text of dark themes, a light one under the dark text of light themes.
fn render_background(
    theme: &Theme,
    (w_log, h_log): (u32, u32),
    (phys_w, phys_h): (u32, u32),
) -> Option<Canvas> {
    let c_bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(14, 17, 23, 255));
    let c_accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
    let mut canvas = Canvas::new(phys_w, phys_h)?;
    if let Some(wp) = render_theme_wallpaper(
        (w_log / 2).max(160),
        (h_log / 2).max(100),
        &theme.meta.id,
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
        let veil = match theme.meta.appearance {
            Appearance::Dark => Color::rgba(6, 9, 14, 96),
            Appearance::Light => Color::rgba(255, 255, 255, 96),
        };
        canvas.fill_rect_fast(0, 0, phys_w as i32, phys_h as i32, veil);
    } else {
        canvas.clear(Color::rgba(
            c_bg.r.saturating_sub(6),
            c_bg.g.saturating_sub(6),
            c_bg.b.saturating_sub(4),
            255,
        ));
    }
    Some(canvas)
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

/// Precise wall-clock seconds (`time()` is coarse and can lag a few ms behind the
/// `CLOCK_REALTIME` timerfd, which would show the old minute right at the boundary).
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Local time strings; the timezone is kept current by [`tz::TzWatch`].
fn current_clock_strings(now: i64) -> (String, String) {
    let now = now as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&now, &mut tm);
    }

    let hm = vexel_i18n::format_time(tm.tm_hour.max(0) as u32, tm.tm_min.max(0) as u32);
    // tm_wday: 0=Sun..6=Sat -> weekday_mon0: 0=Mon..6=Sun
    let weekday_mon0 = ((tm.tm_wday + 6) % 7) as u32;
    let date = vexel_i18n::format_long_date(
        tm.tm_year + 1900,
        (tm.tm_mon + 1).max(1) as u32,
        tm.tm_mday.max(1) as u32,
        weekday_mon0,
    );
    (hm, date)
}

/// `Ctrl+C`/`X`/`V`, which [`TextInput`] would serve from the session clipboard. On the
/// lock screen that is a leak in both directions: pasting plus the reveal button shows
/// the clipboard of the locked session to anyone, and copying a revealed password puts
/// it into the clipboard (and its history).
fn is_clipboard_shortcut(key: InputKey, ctrl: bool) -> bool {
    ctrl && matches!(key, InputKey::Char(c) if matches!(c.to_ascii_lowercase(), 'c' | 'x' | 'v'))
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
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        for s in &mut self.surfaces {
            if s.kind.wl_surface() == surface && s.scale.set_integer_scale(new_factor) {
                s.dirty = true;
            }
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

impl OutputHandler for LockApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.spawn_surface_for_output(output, qh);
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.surfaces.retain(|s| s.wl_output != output);
        self.mark_primary_dirty();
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
        if let Some(s) = self
            .surfaces
            .iter_mut()
            .find(|s| matches!(&s.kind, LockSurfaceKind::Layer(l) if l == layer))
        {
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

impl KeyboardHandler for LockApp {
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
        if self.checking {
            return;
        }
        let key = match event.keysym {
            Keysym::Return | Keysym::KP_Enter => InputKey::Return,
            Keysym::Escape => InputKey::Escape,
            Keysym::BackSpace => InputKey::BackSpace,
            Keysym::Delete => InputKey::Delete,
            Keysym::Left => InputKey::Left,
            Keysym::Right => InputKey::Right,
            Keysym::Home => InputKey::Home,
            Keysym::End => InputKey::End,
            _ => event
                .keysym
                .key_char()
                .map(InputKey::Char)
                .unwrap_or(InputKey::Other),
        };
        self.last_input = Instant::now();
        if is_clipboard_shortcut(key, self.modifiers.ctrl) {
            return;
        }
        match self.password_input.handle_key(
            key,
            event.utf8.as_deref(),
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        ) {
            TextInputEvent::Submitted => {
                self.key_repeater.clear();
                self.submit_password();
            }
            TextInputEvent::Cancelled => {
                self.key_repeater.clear();
                self.withdraw_auth_prompt();
                self.password_input.clear();
                self.error_msg.clear();
                self.mark_primary_dirty();
            }
            TextInputEvent::Changed => {
                self.error_msg.clear();
                self.mark_primary_dirty();
                if matches!(event.keysym, Keysym::BackSpace | Keysym::Delete)
                    || event.utf8.is_some()
                {
                    self.key_repeater
                        .on_press((event.raw_code, event.keysym, event.utf8));
                }
            }
            TextInputEvent::Moved => {
                self.mark_primary_dirty();
            }
            TextInputEvent::Ignored => {}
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
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        layout: u32,
    ) {
        let caps_changed = self.modifiers.caps_lock != modifiers.caps_lock;
        let layout_changed = layout != self.last_layout_group;
        self.modifiers = modifiers;
        if layout_changed {
            self.last_layout_group = layout;
            if let Some(short) = query_wm_keyboard_layout() {
                self.kb_layout_short = short;
            }
        }
        if caps_changed || layout_changed {
            self.mark_primary_dirty();
        }
    }
}

impl PointerHandler for LockApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let Some(surf_idx) = self
                .surfaces
                .iter()
                .position(|s| s.kind.wl_surface() == &ev.surface)
            else {
                continue;
            };
            // Multi-monitor UX: move the unlock card to whichever monitor the pointer enters!
            if surf_idx != self.active_surface_idx
                && matches!(
                    ev.kind,
                    PointerEventKind::Enter { .. } | PointerEventKind::Press { .. }
                )
            {
                let old_idx = self.active_surface_idx;
                self.active_surface_idx = surf_idx;
                if let Some(s) = self.surfaces.get_mut(old_idx) {
                    s.dirty = true;
                }
                if let Some(s) = self.surfaces.get_mut(surf_idx) {
                    s.dirty = true;
                }
            }
            let active_idx = self
                .active_surface_idx
                .min(self.surfaces.len().saturating_sub(1));
            if surf_idx != active_idx {
                continue;
            }
            let primary = &self.surfaces[active_idx];
            let factor = primary.scale.factor();
            let px = (ev.position.0 * factor) as f32;
            let py = (ev.position.1 * factor) as f32;
            let over_btn = primary
                .unlock_btn_rect
                .map(|(x, y, w, h)| px >= x && px <= x + w && py >= y && py <= y + h)
                .unwrap_or(false);
            let over_eye = primary
                .eye_btn_rect
                .map(|r| r.contains(px, py))
                .unwrap_or(false);
            let over_layout = primary
                .layout_btn_rect
                .map(|r| r.contains(px, py))
                .unwrap_or(false);

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if over_btn != self.hover_unlock || over_layout != self.hover_layout {
                        self.hover_unlock = over_btn;
                        self.hover_layout = over_layout;
                        self.mark_primary_dirty();
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hover_unlock || self.hover_layout {
                        self.hover_unlock = false;
                        self.hover_layout = false;
                        self.mark_primary_dirty();
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    self.last_input = Instant::now();
                    if over_eye && !self.checking {
                        self.password_input.toggle_reveal();
                        self.mark_primary_dirty();
                    } else if over_layout {
                        self.switch_kb_layout();
                    } else if over_btn && !self.checking {
                        self.submit_password();
                    }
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
vexel_ui::delegate_fractional_scale!(LockApp);

impl vexel_ui::FractionalScaleHandler for LockApp {
    fn fractional_scale_changed(&mut self, surface: &wl_surface::WlSurface, _factor: f64) {
        for s in &mut self.surfaces {
            if s.kind.wl_surface() == surface {
                s.dirty = true;
            }
        }
    }
}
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
    // `vexel-lock --pam-helper USER`: one PAM conversation over stdin/stdout (see pam.rs).
    // Checked before anything else so that the helper stays a small, short-lived process.
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some(pam::HELPER_FLAG) {
            let user = args.next().unwrap_or_else(current_username);
            std::process::exit(pam::helper_main(&user));
        }
    }

    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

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
    let fractional_scaling = vexel_ui::FractionalScaling::bind(&globals, &qh);
    // Bind shm and load theme BEFORE acquiring ext-session-lock-v1 so any startup error
    // cannot leave the compositor permanently locked!
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");
    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });
    let session_lock_state = SessionLockState::new(&globals, &qh);
    let session_lock = match session_lock_state.lock(&qh) {
        Ok(lock) => {
            info!("using ext-session-lock-v1 for vexel-lock");
            Some(lock)
        }
        Err(_) => None,
    };
    let layer_shell = if session_lock.is_none() {
        Some(
            LayerShell::bind(&globals, &qh)
                .expect("neither ext-session-lock-v1 nor zwlr_layer_shell_v1 available"),
        )
    } else {
        None
    };
    // Before the first clock string: may drop a stale session $TZ (see tz.rs).
    let mut tz_watch = tz::TzWatch::new();
    let (clock_hm, clock_date) = current_clock_strings(unix_now());

    // Send the lock request now, before anything that could take time (fprintd may need
    // seconds to activate): the screen must be locked first, also at lock-before-suspend.
    if let Err(e) = conn.flush() {
        error!("failed to flush session lock request: {e}");
    }

    let username = current_username();
    // The verifier checks for enrolled prints on its own thread, never on this one.
    let (fprint, fprint_rx) = if demo_password.is_none() {
        let (ftx, frx) = waker::channel();
        (
            Some(FingerprintVerifier::spawn(username.clone(), ftx)),
            Some(frx),
        )
    } else {
        (None, None)
    };

    let mut app = LockApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        session_lock_state,
        session_lock,
        layer_shell,
        fractional_scaling,

        surfaces: Vec::new(),
        active_surface_idx: 0,
        theme,
        username,
        hostname: current_hostname(),
        demo_password,

        password_input: TextInput::new_password(),
        modifiers: Modifiers::default(),
        last_layout_group: 0,
        kb_layout_short: query_wm_keyboard_layout().unwrap_or_else(|| "US".into()),
        battery_label: read_battery_label(),
        checking: false,
        checking_since: None,
        last_busy_frame: Instant::now(),
        auth_rx: None,
        auth_prompt: None,
        auth_info: String::new(),
        fprint_rx,
        fprint,
        fprint_hint: String::new(),
        error_msg: String::new(),
        error_until: None,
        error_shake_start: None,
        hover_unlock: false,
        hover_layout: false,
        unlocked: false,
        throttle: throttle::Throttle::default(),
        throttle_shown: None,
        last_input: Instant::now(),

        clock_hm,
        clock_date,
        clock_next_minute: waker::next_minute(unix_now()),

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

    let clock_timer = waker::MinuteTimer::new();
    clock_timer.arm_at(app.clock_next_minute);
    let mut loop_turns: u64 = 0;
    let mut loop_turns_since = Instant::now();

    while !app.unlocked {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        // Before the channels below are drained, so a result sent meanwhile wakes us again.
        waker::drain();
        loop_turns += 1;
        if loop_turns_since.elapsed() >= Duration::from_secs(60) {
            let secs = loop_turns_since.elapsed().as_secs();
            debug!("event loop: {loop_turns} turns in {secs} s");
            loop_turns = 0;
            loop_turns_since = Instant::now();
        }

        if !app.checking {
            if let Some((_, sym, utf8)) = app.key_repeater.poll() {
                let key = match sym {
                    Keysym::BackSpace => InputKey::BackSpace,
                    Keysym::Delete => InputKey::Delete,
                    _ => InputKey::Other,
                };
                app.last_input = Instant::now();
                if matches!(
                    app.password_input
                        .handle_key(key, utf8.as_deref(), false, false, false),
                    TextInputEvent::Changed
                ) {
                    app.error_msg.clear();
                    app.mark_primary_dirty();
                }
            }
        } else if app.last_busy_frame.elapsed() >= BUSY_FRAME {
            // ~10 fps is plenty for the spinner while PAM checks (was a full-screen
            // repaint every 16 ms loop turn).
            app.last_busy_frame = Instant::now();
            app.tick_primary_spinner();
        }

        if let Some(st) = app.error_shake_start {
            if st.elapsed() < Duration::from_millis(360) {
                app.mark_primary_dirty();
            } else {
                app.error_shake_start = None;
                app.mark_primary_dirty();
            }
        }

        // Poll concurrent fprintd biometric verification
        let mut fprint_unlocked = false;
        let mut fprint_dirty = false;
        if let Some(ref rx) = app.fprint_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    FingerprintEvent::Ready => {
                        app.fprint_hint = vexel_i18n::t("lock.fprint_prompt");
                        fprint_dirty = true;
                    }
                    FingerprintEvent::Matched => {
                        info!("vexel-lock unlocked via fprintd fingerprint");
                        fprint_unlocked = true;
                        break;
                    }
                    FingerprintEvent::Retry(msg) => {
                        app.error_msg = msg;
                        app.error_until = Some(Instant::now() + Duration::from_secs(3));
                        app.error_shake_start = Some(Instant::now());
                        fprint_dirty = true;
                    }
                    FingerprintEvent::Unavailable(msg) => {
                        // Password only from now on; keep the reason visible.
                        app.fprint_hint = msg;
                        app.fprint = None;
                        fprint_dirty = true;
                    }
                }
            }
        }
        if fprint_dirty {
            app.mark_primary_dirty();
        }
        if fprint_unlocked {
            app.fprint = None;
            if let Some(lock) = app.session_lock.take() {
                lock.unlock();
                let _ = event_queue.roundtrip(&mut app);
            }
            app.unlocked = true;
            break;
        }

        // Check async auth events (several may be queued: message, prompt, verdict)
        let mut auth_unlocked = false;
        while let Some(rx) = &app.auth_rx {
            match rx.try_recv() {
                Ok(AuthEvent::Prompt { text, echo, reply }) => {
                    app.show_auth_prompt(text, echo, reply);
                }
                Ok(AuthEvent::Message { text, is_error }) => {
                    if is_error {
                        app.error_msg = text;
                        app.error_until = Some(Instant::now() + Duration::from_secs(6));
                    } else {
                        app.auth_info = text;
                    }
                    app.mark_primary_dirty();
                }
                Ok(AuthEvent::Done(res)) => {
                    app.end_auth_attempt();
                    match res {
                        AuthResult::Success => {
                            auth_unlocked = true;
                        }
                        AuthResult::Failed(msg) => {
                            app.throttle.record_failure(Instant::now());
                            app.error_msg = msg;
                            app.error_until = Some(Instant::now() + Duration::from_secs(4));
                            app.error_shake_start = Some(Instant::now());
                        }
                        AuthResult::Cancelled => {}
                    }
                    app.mark_primary_dirty();
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    app.end_auth_attempt();
                    app.throttle.record_failure(Instant::now());
                    app.error_msg = vexel_i18n::t("lock.wrong_password");
                    app.error_until = Some(Instant::now() + Duration::from_secs(4));
                    app.error_shake_start = Some(Instant::now());
                    app.mark_primary_dirty();
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if auth_unlocked {
            info!("vexel-lock unlocked successfully");
            // Dropping the verifier kills fprintd-verify and frees the reader.
            app.fprint = None;
            if let Some(lock) = app.session_lock.take() {
                lock.unlock();
                let _ = event_queue.roundtrip(&mut app);
            }
            app.unlocked = true;
            break;
        }

        // The clock shows minutes: refresh at each minute boundary (timerfd, also fires
        // after resume and when the wall clock is set). Timezone changes show up then too.
        // The clock is always shown while locked; `check` is rate-limited to one look at
        // /etc/localtime per 5 s on wakeups we get anyway.
        let zone_changed = tz_watch.check();
        let now_unix = unix_now();
        if clock_timer.take_fired() || zone_changed || now_unix >= app.clock_next_minute {
            app.clock_next_minute = waker::next_minute(now_unix);
            clock_timer.arm_at(app.clock_next_minute);
            let (hm, date) = current_clock_strings(now_unix);
            if hm != app.clock_hm || date != app.clock_date {
                app.clock_hm = hm;
                app.clock_date = date;
                app.battery_label = read_battery_label();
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

        let throttle_secs = app.throttle.remaining_secs(Instant::now());
        if throttle_secs != app.throttle_shown {
            app.throttle_shown = throttle_secs;
            app.mark_primary_dirty();
        }
        app.clear_stale_input();

        for idx in 0..app.surfaces.len() {
            let s = &app.surfaces[idx];
            if (s.dirty || s.spinner_tick) && s.configured {
                app.render_surface(idx);
            }
        }

        let _ = conn.flush();

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfds = [
                libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: waker::fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: clock_timer.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let poll_ms = app.poll_timeout_ms(clock_timer.fd().is_some());
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, poll_ms) };
            let pfd = pfds[0];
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
}

fn query_wm_keyboard_layout() -> Option<String> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(2, IpcMethod::GetKeyboardLayout);
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    let info: vexel_protocol::KeyboardLayoutInfo = serde_json::from_value(resp.result?).ok()?;
    Some(info.active_short)
}

fn switch_wm_keyboard_layout() -> Option<String> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(3, IpcMethod::SwitchKeyboardLayout);
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    let info: vexel_protocol::KeyboardLayoutInfo = serde_json::from_value(resp.result?).ok()?;
    Some(info.active_short)
}

fn read_battery_label() -> Option<String> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if kind.trim() != "Battery" {
            continue;
        }
        if let Ok(p) = std::fs::read_to_string(path.join("present")) {
            if p.trim() == "0" {
                continue;
            }
        }
        // Skip wireless mouse/keyboard/gamepad device batteries on desktops
        if let Ok(scope) = std::fs::read_to_string(path.join("scope")) {
            if scope.trim().eq_ignore_ascii_case("Device") {
                continue;
            }
        }
        let Ok(cap) = std::fs::read_to_string(path.join("capacity")).and_then(|s| {
            s.trim()
                .parse::<u8>()
                .map_err(|_| std::io::Error::other("parse"))
        }) else {
            continue;
        };
        let status = std::fs::read_to_string(path.join("status")).unwrap_or_default();
        let st = status.trim();
        let prefix = if st.eq_ignore_ascii_case("Charging") {
            "CHG "
        } else if st.eq_ignore_ascii_case("Full") || st.eq_ignore_ascii_case("Not charging") {
            "AC "
        } else {
            "BAT "
        };
        return Some(format!("{prefix}{cap}%"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_shortcuts_are_swallowed_on_the_lock_screen() {
        for c in ['c', 'x', 'v', 'C', 'X', 'V'] {
            assert!(is_clipboard_shortcut(InputKey::Char(c), true), "{c}");
            // Without Ctrl they are ordinary password characters.
            assert!(!is_clipboard_shortcut(InputKey::Char(c), false), "{c}");
        }
        // Editing shortcuts that do not touch the clipboard keep working.
        for c in ['a', 'u', 'k', 'w'] {
            assert!(!is_clipboard_shortcut(InputKey::Char(c), true), "{c}");
        }
        assert!(!is_clipboard_shortcut(InputKey::BackSpace, true));
    }
    #[test]
    fn clock_and_date_are_readable_on_the_background_of_every_theme() {
        fn luminance(rgb: [u8; 3]) -> f32 {
            let [r, g, b] = rgb.map(|c| {
                let c = f32::from(c) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        fn contrast(a: f32, b: f32) -> f32 {
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }

        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../themes");
        let mut checked = 0;
        for file in std::fs::read_dir(dir).unwrap().flatten() {
            let theme = Theme::from_file(file.path()).unwrap();
            let (w, h) = (640u32, 360u32);
            let background = render_background(&theme, (1920, 1080), (w, h)).unwrap();
            let pixels = background.as_rgba_bytes();
            for (name, hex) in [
                ("clock", &theme.colors.text_primary),
                ("date", &theme.colors.text_secondary),
            ] {
                let c = Color::from_hex_or(hex, Color::BLACK);
                let text = luminance([c.r, c.g, c.b]);
                // The band in the middle that holds both lines.
                let worst = (h * 16 / 100..h * 30 / 100)
                    .flat_map(|y| (w / 4..w * 3 / 4).map(move |x| ((y * w + x) * 4) as usize))
                    .map(|i| contrast(text, luminance([pixels[i], pixels[i + 1], pixels[i + 2]])))
                    .fold(f32::MAX, f32::min);
                eprintln!("{} {name} {worst}", theme.meta.id);
                assert!(worst >= 4.5, "{} on {}: {worst}", name, theme.meta.id);
            }
            checked += 1;
        }
        assert!(checked >= 4);
    }
}
