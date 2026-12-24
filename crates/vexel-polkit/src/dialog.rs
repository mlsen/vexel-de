use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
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
            KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{
    draw_spinner, Canvas, Color, InputKey, KeyRepeater, TextAlign, TextEngine, TextInput,
    TextInputEvent, TextStyle, UiRect,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

const BTN_LEFT: u32 = 0x110;
const DIALOG_W: u32 = 524;
const DIALOG_H: u32 = 336;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");

#[derive(Debug, Clone)]
pub struct AuthPromptRequest {
    pub action_id: String,
    pub message: String,
    pub username: String,
    pub error_hint: String,
}

#[derive(Debug, Clone)]
pub enum PromptOutcome {
    Authenticated,
    Cancelled,
}

/// Checks a password. The second argument takes messages to show while that is going on.
type VerifyFn = Arc<dyn Fn(&str, &dyn Fn(String)) -> Result<(), String> + Send + Sync>;

/// What the checking thread reports to the dialog.
enum AuthEvent {
    Info(String),
    Done(Result<(), String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogHit {
    Cancel,
    Submit,
    Eye,
}

struct PromptApp {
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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    done: Option<PromptOutcome>,

    theme: Theme,
    req: AuthPromptRequest,
    password_input: TextInput,
    modifiers: Modifiers,
    verify_fn: VerifyFn,
    checking: bool,
    checking_since: Option<Instant>,
    /// What PAM asks for besides the password, e.g. a finger on the reader.
    auth_info: Option<String>,
    auth_rx: Option<Receiver<AuthEvent>>,
    error_shake_start: Option<Instant>,
    hovered: Option<DialogHit>,
    cancel_rect: (f32, f32, f32, f32),
    submit_rect: (f32, f32, f32, f32),
    eye_rect: Option<UiRect>,

    text_engine: TextEngine,
    canvas: Option<Canvas>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl PromptApp {
    fn submit_password(&mut self) {
        if self.checking {
            return;
        }
        if self.password_input.is_empty() {
            self.error_shake_start = Some(Instant::now());
            self.dirty = true;
            return;
        }
        self.checking = true;
        self.checking_since = Some(Instant::now());
        self.req.error_hint.clear();
        self.dirty = true;

        let mut pw = self.password_input.text().to_string();
        self.password_input.clear();
        let verify = self.verify_fn.clone();
        let (tx, rx) = mpsc::channel();
        self.auth_rx = Some(rx);
        if let Err(err) = std::thread::Builder::new()
            .name("vexel-polkit-auth".into())
            .spawn(move || {
                let res = verify(&pw, &|info| {
                    let _ = tx.send(AuthEvent::Info(info));
                });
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
            self.req.error_hint = format!("auth thread error: {err}");
            self.dirty = true;
        }
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<DialogHit> {
        let inside =
            |(x, y, w, h): (f32, f32, f32, f32)| px >= x && px <= x + w && py >= y && py <= y + h;
        if let Some(eye) = self.eye_rect {
            if eye.contains(px, py) {
                return Some(DialogHit::Eye);
            }
        }
        if inside(self.submit_rect) {
            Some(DialogHit::Submit)
        } else if inside(self.cancel_rect) {
            Some(DialogHit::Cancel)
        } else {
            None
        }
    }

    fn render(&mut self) {
        if !self.configured {
            return;
        }
        let (phys_w, phys_h) = self.scale.buffer_size(DIALOG_W, DIALOG_H);
        let s = vexel_ui::ui_layout_scale(self.scale.factor() as f32);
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
            Color::from_hex_or(&self.theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let c_title = Color::from_hex_or(&self.theme.colors.titlebar, Color::rgba(20, 24, 32, 255));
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
            Color::rgba(164, 174, 194, 255),
        );
        let c_muted = Color::from_hex_or(
            &self.theme.colors.text_muted,
            Color::rgba(112, 122, 142, 255),
        );
        let c_err = Color::from_hex_or(&self.theme.colors.err, Color::rgba(235, 92, 102, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w, h, 12.0 * s, c_surface);
        canvas.stroke_rounded_rect(
            0.0,
            0.0,
            w,
            h,
            12.0 * s,
            (1.5 * s).max(1.0),
            if !self.req.error_hint.is_empty() {
                c_err
            } else {
                c_accent
            },
        );

        // Header bar
        let hdr_h = 46.0 * s;
        canvas.fill_rounded_rect(2.0 * s, 2.0 * s, w - 4.0 * s, hdr_h, 10.0 * s, c_title);
        canvas.fill_rect_fast(2, (hdr_h - 4.0 * s) as i32, phys_w as i32 - 4, 1, c_border);

        // Shield badge
        canvas.fill_rounded_rect(16.0 * s, 11.0 * s, 26.0 * s, 24.0 * s, 6.0 * s, c_accent);
        self.text_engine.draw_text(
            canvas,
            "ID",
            (16.0 * s) as i32,
            (11.0 * s) as i32,
            (26.0 * s) as i32,
            (24.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.0 * s,
                bold: true,
                color: c_accent_txt,
                align: TextAlign::Center,
            },
        );
        let title_str = vexel_i18n::t("polkit.title");
        self.text_engine.draw_text(
            canvas,
            &title_str,
            (50.0 * s) as i32,
            (8.0 * s) as i32,
            (w - 66.0 * s) as i32,
            (30.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Message (wrapped up to 2-3 lines cleanly) & ellipsized User/Action ID
        let msg_h = self.text_engine.draw_text_wrapped(
            canvas,
            &self.req.message,
            (18.0 * s) as i32,
            (56.0 * s) as i32,
            (w - 36.0 * s) as i32,
            (46.0 * s) as i32,
            1.34,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        ) as f32;
        let meta_y = (58.0 * s + msg_h + 6.0 * s).min(108.0 * s);
        self.text_engine.draw_text_ellipsized(
            canvas,
            &vexel_i18n::tf(
                "polkit.user_action",
                &[
                    ("user", &self.req.username),
                    ("action", &self.req.action_id),
                ],
            ),
            (18.0 * s) as i32,
            meta_y as i32,
            (w - 36.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 10.5 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Password box with horizontal shake on wrong password, spinner while checking,
        // Caps Lock pill, caret & eye reveal toggle!
        let shake_dx = self
            .error_shake_start
            .map(|st| {
                let t = st.elapsed().as_secs_f32();
                if t < 0.32 {
                    let decay = 1.0 - (t / 0.32);
                    (t * 42.0).sin() * 8.0 * decay * s
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let inp_x = 18.0 * s + shake_dx;
        let inp_y = (meta_y + 26.0 * s).max(134.0 * s);
        let inp_w = w - 36.0 * s;
        let inp_h = 38.0 * s;
        self.eye_rect = None;

        if self.checking {
            canvas.fill_rounded_rect(
                inp_x,
                inp_y,
                inp_w,
                inp_h,
                7.0 * s,
                Color::rgba(0, 0, 0, 80),
            );
            canvas.stroke_rounded_rect(
                inp_x,
                inp_y,
                inp_w,
                inp_h,
                7.0 * s,
                (1.5 * s).max(1.0),
                c_border,
            );
            let elapsed = self
                .checking_since
                .map(|t| t.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            draw_spinner(
                canvas,
                inp_x + 20.0 * s,
                inp_y + inp_h * 0.5,
                7.5 * s,
                2.0 * s,
                elapsed,
                c_accent,
            );
            let chk = self
                .auth_info
                .clone()
                .unwrap_or_else(|| vexel_i18n::t("lock.checking_password"));
            self.text_engine.draw_text_ellipsized(
                canvas,
                &chk,
                (inp_x + 36.0 * s) as i32,
                inp_y as i32,
                (inp_w - 46.0 * s) as i32,
                inp_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            let ph = vexel_i18n::t("polkit.password_placeholder");
            let caps_str = vexel_i18n::t("ux.caps_lock");
            let caps_opt = if self.modifiers.caps_lock {
                Some(caps_str.as_str())
            } else {
                None
            };
            let res = self.password_input.render(
                canvas,
                &mut self.text_engine,
                inp_x,
                inp_y,
                inp_w,
                inp_h,
                s,
                &self.theme,
                &ph,
                13.5 * s,
                caps_opt,
            );
            if !self.req.error_hint.is_empty() {
                canvas.stroke_rounded_rect(
                    inp_x,
                    inp_y,
                    inp_w,
                    inp_h,
                    (5.0 * s).min(inp_h * 0.35),
                    1.5 * s,
                    c_err,
                );
            }
            self.eye_rect = res.action_rect;
        }

        if !self.req.error_hint.is_empty() {
            self.text_engine.draw_text_ellipsized(
                canvas,
                &self.req.error_hint,
                (18.0 * s) as i32,
                (inp_y + inp_h + 8.0 * s) as i32,
                (w - 36.0 * s) as i32,
                (20.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: true,
                    color: c_err,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }

        // Bottom Buttons: Cancel + Authenticate
        let btn_y = h - 50.0 * s;
        let btn_h = 34.0 * s;
        let submit_w = 156.0 * s;
        let cancel_w = 114.0 * s;
        let submit_x = w - 18.0 * s - submit_w;
        let cancel_x = submit_x - 10.0 * s - cancel_w;

        self.cancel_rect = (cancel_x, btn_y, cancel_w, btn_h);
        self.submit_rect = (submit_x, btn_y, submit_w, btn_h);

        canvas.fill_rounded_rect(
            cancel_x,
            btn_y,
            cancel_w,
            btn_h,
            7.0 * s,
            if self.hovered == Some(DialogHit::Cancel) {
                c_border
            } else {
                c_title
            },
        );
        canvas.stroke_rounded_rect(cancel_x, btn_y, cancel_w, btn_h, 7.0 * s, 1.0, c_border);
        let cancel_lbl = vexel_i18n::t("common.cancel");
        self.text_engine.draw_text(
            canvas,
            &cancel_lbl,
            cancel_x as i32,
            btn_y as i32,
            cancel_w as i32,
            btn_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.0 * s,
                color: c_text_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        canvas.fill_rounded_rect(
            submit_x,
            btn_y,
            submit_w,
            btn_h,
            7.0 * s,
            if self.hovered == Some(DialogHit::Submit) {
                c_accent
            } else {
                c_accent.with_alpha(225)
            },
        );
        let auth_lbl = vexel_i18n::t("polkit.authenticate");
        self.text_engine.draw_text(
            canvas,
            &auth_lbl,
            submit_x as i32,
            btn_y as i32,
            submit_w as i32,
            btn_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.0 * s,
                bold: true,
                color: c_accent_txt,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = self.layer.wl_surface();
            self.scale.apply(wl_surf, DIALOG_W, DIALOG_H);
            let _ = buffer.attach_to(wl_surf);
            wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            wl_surf.commit();
        }
        self.dirty = false;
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

pub fn show_auth_prompt(
    req: AuthPromptRequest,
    cancelled: Arc<AtomicBool>,
    verify_fn: VerifyFn,
) -> PromptOutcome {
    let Ok(conn) = Connection::connect_to_env() else {
        return PromptOutcome::Cancelled;
    };
    let Ok((globals, mut event_queue)) = registry_queue_init(&conn) else {
        return PromptOutcome::Cancelled;
    };
    let qh = event_queue.handle();

    let Ok(compositor_state) = CompositorState::bind(&globals, &qh) else {
        return PromptOutcome::Cancelled;
    };
    let Ok(layer_shell) = LayerShell::bind(&globals, &qh) else {
        return PromptOutcome::Cancelled;
    };
    let Ok(shm) = Shm::bind(&globals, &qh) else {
        return PromptOutcome::Cancelled;
    };
    let Ok(pool) = SlotPool::new((DIALOG_W * DIALOG_H * 4 * 4) as usize, &shm) else {
        return PromptOutcome::Cancelled;
    };

    let wl_surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&wl_surface, &qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        wl_surface,
        Layer::Overlay,
        Some("vexel-polkit"),
        None,
    );
    layer.set_size(DIALOG_W, DIALOG_H);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    if let Some(locale) = vexel_ui::query_wm_locale() {
        crate::follow_locale(&locale);
    }
    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });

    let mut app = PromptApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        layer_shell,
        layer,
        pool,
        scale,
        configured: false,
        dirty: true,
        done: None,
        theme,
        req,
        password_input: TextInput::new_password(),
        modifiers: Modifiers::default(),
        verify_fn,
        checking: false,
        checking_since: None,
        auth_info: None,
        auth_rx: None,
        error_shake_start: None,
        hovered: None,
        cancel_rect: (0.0, 0.0, 0.0, 0.0),
        submit_rect: (0.0, 0.0, 0.0, 0.0),
        eye_rect: None,
        text_engine: TextEngine::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        key_repeater: KeyRepeater::desktop_default(),
    };

    while app.done.is_none() && !cancelled.load(Ordering::Relaxed) {
        if event_queue.dispatch_pending(&mut app).is_err()
            || app.done.is_some()
            || cancelled.load(Ordering::Relaxed)
        {
            break;
        }
        if !app.checking {
            if let Some((_, sym, utf8)) = app.key_repeater.poll() {
                let key = match sym {
                    Keysym::BackSpace => InputKey::BackSpace,
                    Keysym::Delete => InputKey::Delete,
                    _ => InputKey::Other,
                };
                if matches!(
                    app.password_input
                        .handle_key(key, utf8.as_deref(), false, false, false),
                    TextInputEvent::Changed
                ) {
                    app.req.error_hint.clear();
                    app.dirty = true;
                }
            }
        } else {
            app.dirty = true;
        }
        if let Some(st) = app.error_shake_start {
            if st.elapsed() < Duration::from_millis(340) {
                app.dirty = true;
            } else {
                app.error_shake_start = None;
                app.dirty = true;
            }
        }
        if let Some(rx) = &app.auth_rx {
            match rx.try_recv() {
                Ok(AuthEvent::Info(info)) => {
                    app.auth_info = Some(info);
                    app.dirty = true;
                }
                Ok(AuthEvent::Done(res)) => {
                    app.checking = false;
                    app.checking_since = None;
                    app.auth_info = None;
                    app.auth_rx = None;
                    match res {
                        Ok(()) => {
                            app.done = Some(PromptOutcome::Authenticated);
                            break;
                        }
                        Err(err) => {
                            app.req.error_hint = err;
                            app.error_shake_start = Some(Instant::now());
                            app.dirty = true;
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    app.checking = false;
                    app.checking_since = None;
                    app.auth_info = None;
                    app.auth_rx = None;
                    app.req.error_hint = vexel_i18n::t("polkit.auth_failed");
                    app.error_shake_start = Some(Instant::now());
                    app.dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if app.dirty && app.configured {
            app.render();
        }
        let _ = conn.flush();
        if app.done.is_some() || cancelled.load(Ordering::Relaxed) {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let idle = if app.checking || app.error_shake_start.is_some() {
                16
            } else {
                250
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(idle);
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

    app.done.unwrap_or(PromptOutcome::Cancelled)
}

impl CompositorHandler for PromptApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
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

impl OutputHandler for PromptApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for PromptApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.done = Some(PromptOutcome::Cancelled);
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

impl SeatHandler for PromptApp {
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

impl KeyboardHandler for PromptApp {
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
        if event.keysym == Keysym::Escape {
            self.key_repeater.clear();
            self.done = Some(PromptOutcome::Cancelled);
            return;
        }
        if self.checking {
            return;
        }
        let key = match event.keysym {
            Keysym::Return | Keysym::KP_Enter => InputKey::Return,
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
            TextInputEvent::Changed => {
                self.req.error_hint.clear();
                self.dirty = true;
                if matches!(event.keysym, Keysym::BackSpace | Keysym::Delete)
                    || event.utf8.is_some()
                {
                    self.key_repeater
                        .on_press((event.raw_code, event.keysym, event.utf8));
                }
            }
            TextInputEvent::Moved => {
                self.dirty = true;
            }
            TextInputEvent::Cancelled | TextInputEvent::Ignored => {}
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
        _: u32,
    ) {
        let caps_changed = self.modifiers.caps_lock != modifiers.caps_lock;
        self.modifiers = modifiers;
        if caps_changed {
            self.dirty = true;
        }
    }
}

impl PointerHandler for PromptApp {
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
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let h = self.hit_test(px, py);
                    if h != self.hovered {
                        self.hovered = h;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    match self.hit_test(px, py) {
                        Some(DialogHit::Cancel) => self.done = Some(PromptOutcome::Cancelled),
                        Some(DialogHit::Submit) if !self.checking => {
                            self.submit_password();
                        }
                        Some(DialogHit::Eye) if !self.checking => {
                            self.password_input.toggle_reveal();
                            self.dirty = true;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for PromptApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(PromptApp);
vexel_ui::delegate_fractional_scale!(PromptApp);

impl vexel_ui::FractionalScaleHandler for PromptApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
delegate_output!(PromptApp);
delegate_shm!(PromptApp);
delegate_seat!(PromptApp);
delegate_keyboard!(PromptApp);
delegate_pointer!(PromptApp);
delegate_layer!(PromptApp);
delegate_registry!(PromptApp);

impl ProvidesRegistryState for PromptApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
