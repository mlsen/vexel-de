use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::json;
use smithay::{
    desktop::{PopupManager, Space, Window, WindowSurfaceType},
    input::{Seat, SeatState},
    output::Output,
    reexports::{
        calloop::{LoopHandle, LoopSignal},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle, Resource,
        },
    },
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{with_states, CompositorClientState, CompositorState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::xdg::{
            decoration::XdgDecorationState, SurfaceCachedState, ToplevelSurface, XdgShellState,
            XdgToplevelSurfaceData,
        },
        shm::ShmState,
    },
};
use tracing::{info, warn};
use vexel_protocol::{
    IpcMethod, IpcRequest, IpcResponse, SnapZone, SystemStats, Theme, VexelConfig, WindowInfo,
};

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Debug, Clone)]
pub struct WindowMeta {
    pub id: u64,
    pub ssd: bool,
    pub snap: Option<SnapZone>,
    pub saved_geometry: Option<Rectangle<i32, Logical>>,
    pub minimized: bool,
}

pub struct VexelState {
    pub start_time: Instant,
    pub display_handle: DisplayHandle,
    #[allow(dead_code)]
    pub loop_handle: LoopHandle<'static, VexelState>,
    pub loop_signal: LoopSignal,

    pub space: Space<Window>,
    pub output: Option<Output>,
    pub output_size: Size<i32, Logical>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    #[allow(dead_code)]
    pub xdg_decoration_state: XdgDecorationState,
    pub shm_state: ShmState,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<VexelState>,
    pub data_device_state: DataDeviceState,
    pub popups: PopupManager,

    pub seat: Seat<VexelState>,
    pub pointer_location: Point<f64, Logical>,
    pub modifiers_logo: bool,
    pub modifiers_alt: bool,

    pub config_path: Option<PathBuf>,
    pub config: VexelConfig,
    pub themes_dir: PathBuf,
    pub theme: Theme,
    pub socket_name: String,

    pub snap_preview: Option<SnapZone>,
    pub last_titlebar_click: Option<(u32, Instant)>,

    pub next_window_id: u64,
    pub cascade_step: i32,
    pub window_meta: HashMap<u32, WindowMeta>,
}

impl VexelState {
    pub fn new(
        display: &mut Display<Self>,
        loop_handle: LoopHandle<'static, Self>,
        loop_signal: LoopSignal,
        config_path: Option<PathBuf>,
        config: VexelConfig,
        themes_dir: PathBuf,
        theme: Theme,
        socket_name: String,
    ) -> Self {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);

        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        seat.add_keyboard(Default::default(), 250, 25)
            .expect("failed to initialize xkb keyboard");
        seat.add_pointer();

        Self {
            start_time: Instant::now(),
            display_handle: dh,
            loop_handle,
            loop_signal,
            space: Space::default(),
            output: None,
            output_size: Size::from((1280, 800)),
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            popups: PopupManager::default(),
            seat,
            pointer_location: Point::from((0.0, 0.0)),
            modifiers_logo: false,
            modifiers_alt: false,
            config_path,
            config,
            themes_dir,
            theme,
            socket_name,
            snap_preview: None,
            last_titlebar_click: None,
            next_window_id: 1,
            cascade_step: 0,
            window_meta: HashMap::new(),
        }
    }

    pub fn bg_clear_color(&self) -> [f32; 4] {
        parse_hex_rgba(&self.theme.colors.bg).unwrap_or([0.08, 0.09, 0.12, 1.0])
    }

    pub fn window_key(window: &Window) -> Option<u32> {
        window.toplevel().map(|t| t.wl_surface().id().protocol_id())
    }

    pub fn window_has_ssd(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.ssd)
            .unwrap_or(true)
    }

    pub fn window_is_snapped(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.snap.is_some())
            .unwrap_or(false)
    }

    pub fn clear_window_snap(&mut self, window: &Window) {
        if let Some(key) = Self::window_key(window) {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.snap = None;
            }
        }
    }

    pub fn set_window_ssd(&mut self, surface: &ToplevelSurface, ssd: bool) {
        let key = surface.wl_surface().id().protocol_id();
        if let Some(meta) = self.window_meta.get_mut(&key) {
            meta.ssd = ssd;
        }
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.space
            .element_under(pos)
            .and_then(|(window, location)| {
                window
                    .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + location).to_f64()))
            })
    }

    pub fn focused_window(&self) -> Option<Window> {
        let focused_surface = self.seat.get_keyboard()?.current_focus()?;
        self.space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == &focused_surface)
                    .unwrap_or(false)
            })
            .cloned()
    }

    pub fn focus_window(&mut self, window: &Window, serial: Serial) {
        self.space.raise_element(window, true);
        if let Some(toplevel) = window.toplevel() {
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, Some(toplevel.wl_surface().clone()), serial);
            }
        }
        self.refresh_toplevel_activation();
    }

    pub fn refresh_toplevel_activation(&self) {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        for window in self.space.elements() {
            if let Some(toplevel) = window.toplevel() {
                let is_active = focused
                    .as_ref()
                    .map(|s| s == toplevel.wl_surface())
                    .unwrap_or(false);
                toplevel.with_pending_state(|state| {
                    if is_active {
                        state.states.set(xdg_toplevel::State::Activated);
                    } else {
                        state.states.unset(xdg_toplevel::State::Activated);
                    }
                });
                toplevel.send_pending_configure();
            }
        }
    }

    pub fn snap_zone_outer_rect(&self, zone: SnapZone) -> Rectangle<i32, Logical> {
        let w = self.output_size.w.max(320);
        let h = self.output_size.h.max(240);
        match zone {
            SnapZone::Left => Rectangle::new((0, 0).into(), (w / 2, h).into()),
            SnapZone::Right => Rectangle::new((w / 2, 0).into(), (w - w / 2, h).into()),
            SnapZone::Maximize => Rectangle::new((0, 0).into(), (w, h).into()),
            SnapZone::TopLeft => Rectangle::new((0, 0).into(), (w / 2, h / 2).into()),
            SnapZone::TopRight => Rectangle::new((w / 2, 0).into(), (w - w / 2, h / 2).into()),
            SnapZone::BottomLeft => Rectangle::new((0, h / 2).into(), (w / 2, h - h / 2).into()),
            SnapZone::BottomRight => {
                Rectangle::new((w / 2, h / 2).into(), (w - w / 2, h - h / 2).into())
            }
        }
    }

    pub fn snap_window(&mut self, window: &Window, zone: SnapZone) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let key = toplevel.wl_surface().id().protocol_id();
        let outer = self.snap_zone_outer_rect(zone);
        let has_ssd = self.window_has_ssd(window);
        let tb_h = if has_ssd {
            self.theme.scaled_titlebar_height().max(26) as i32
        } else {
            0
        };
        let bw = self.theme.geometry.border_width.max(1) as i32;

        let target_loc = Point::from((outer.loc.x + bw, outer.loc.y + tb_h + bw));
        let target_size = Size::from((
            (outer.size.w - bw * 2).max(160),
            (outer.size.h - tb_h - bw * 2).max(100),
        ));

        let output_w = self.output_size.w.max(320);
        let output_h = self.output_size.h.max(240);

        let meta = self.window_meta.entry(key).or_insert_with(|| {
            let id = self.next_window_id;
            self.next_window_id += 1;
            WindowMeta {
                id,
                ssd: true,
                snap: None,
                saved_geometry: None,
                minimized: false,
            }
        });

        // Save floating geometry before first snap
        if meta.snap.is_none() {
            if let Some(loc) = self.space.element_location(window) {
                let size = window.geometry().size;
                meta.saved_geometry = Some(Rectangle::new(loc, size));
            }
        }

        // Toggle unmaximize when requesting Maximize on an already maximized window
        if zone == SnapZone::Maximize && meta.snap == Some(SnapZone::Maximize) {
            let restore = meta.saved_geometry.take().unwrap_or_else(|| {
                Rectangle::new(
                    (80, tb_h + 48).into(),
                    ((output_w * 2) / 3, (output_h * 2) / 3).into(),
                )
            });
            meta.snap = None;
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.size = Some(restore.size);
            });
            toplevel.send_configure();
            self.space.map_element(window.clone(), restore.loc, true);
            return;
        }

        meta.snap = Some(zone);
        toplevel.with_pending_state(|state| {
            if zone == SnapZone::Maximize {
                state.states.set(xdg_toplevel::State::Maximized);
            } else {
                state.states.unset(xdg_toplevel::State::Maximized);
            }
            state.size = Some(target_size);
        });
        toplevel.send_configure();
        self.space.map_element(window.clone(), target_loc, true);
    }

    /// If a window is currently maximized or snapped, restore its floating size centered under the pointer.
    pub fn unsnap_for_drag(
        &mut self,
        window: &Window,
        pointer_loc: Point<f64, Logical>,
    ) -> Point<i32, Logical> {
        let Some(toplevel) = window.toplevel() else {
            return self.space.element_location(window).unwrap_or_default();
        };
        let key = toplevel.wl_surface().id().protocol_id();
        let tb_h = if self.window_has_ssd(window) {
            self.theme.scaled_titlebar_height().max(26) as i32
        } else {
            0
        };

        let saved = self.window_meta.get_mut(&key).and_then(|meta| {
            if meta.snap.is_some() {
                meta.snap = None;
                Some(meta.saved_geometry.take())
            } else {
                None
            }
        });

        if let Some(maybe_rect) = saved {
            let restore_size = maybe_rect
                .map(|r| r.size)
                .filter(|s| s.w >= 200 && s.h >= 120)
                .unwrap_or_else(|| Size::from((720, 460)));

            let new_x = (pointer_loc.x.round() as i32 - restore_size.w / 2).max(8);
            let new_y = (pointer_loc.y.round() as i32 + tb_h / 2).max(tb_h + 2);
            let new_loc = Point::from((new_x, new_y));

            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.size = Some(restore_size);
            });
            toplevel.send_configure();
            self.space.map_element(window.clone(), new_loc, true);
            return new_loc;
        }

        self.space.element_location(window).unwrap_or_default()
    }

    pub fn minimize_window(&mut self, window: &Window) {
        // Until M2 taskbar can restore minimized windows visually, cycle the window to the back
        // and unfocus it so it never becomes unreachable during M1a testing.
        let other = self
            .space
            .elements()
            .rev()
            .find(|w| *w != window)
            .cloned();
        if let Some(next) = other {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.focus_window(&next, serial);
        } else if let Some(kb) = self.seat.get_keyboard() {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            kb.set_focus(self, None, serial);
            self.refresh_toplevel_activation();
        }
    }

    pub fn close_focused(&mut self) {
        if let Some(win) = self.focused_window() {
            if let Some(toplevel) = win.toplevel() {
                toplevel.send_close();
            }
        }
    }

    pub fn load_theme(&mut self, name: &str) -> Result<String, String> {
        let filename = if name.ends_with(".toml") {
            name.to_string()
        } else {
            format!("{name}.toml")
        };
        let path = self.themes_dir.join(filename);
        let mut theme = Theme::from_file(&path)
            .map_err(|e| format!("failed to load theme from {}: {e}", path.display()))?;
        if let Some(scale) = self.config.ui_scale {
            theme.typography.ui_scale = scale;
        }
        let display_name = theme.meta.name.clone();
        self.theme = theme;
        Ok(display_name)
    }

    pub fn reload_config_and_theme(&mut self) -> Result<(), String> {
        if let Some(path) = &self.config_path {
            match VexelConfig::from_file(path) {
                Ok(cfg) => {
                    info!(path = %path.display(), binds = cfg.keybinds.len(), "reloaded vexel.kdl");
                    self.config = cfg;
                }
                Err(err) => {
                    warn!(error = %err, "failed to reload vexel.kdl");
                    return Err(format!("config reload failed: {err}"));
                }
            }
        }
        let theme_id = self.config.theme.clone();
        self.load_theme(&theme_id)?;
        Ok(())
    }

    pub fn list_window_infos(&self) -> Vec<WindowInfo> {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        let output_name = self
            .output
            .as_ref()
            .map(|o| o.name())
            .unwrap_or_else(|| "winit-0".to_string());

        self.space
            .elements()
            .filter_map(|win| {
                let toplevel = win.toplevel()?;
                let surface = toplevel.wl_surface();
                let key = surface.id().protocol_id();
                let meta = self.window_meta.get(&key);

                let (app_id, title) = with_states(surface, |states| {
                    let data = states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .map(|d| d.lock().unwrap());
                    match data {
                        Some(d) => (
                            d.app_id.clone().unwrap_or_default(),
                            d.title.clone().unwrap_or_default(),
                        ),
                        None => (String::new(), String::new()),
                    }
                });

                Some(WindowInfo {
                    id: meta.map(|m| m.id).unwrap_or(key as u64),
                    app_id,
                    title,
                    output: output_name.clone(),
                    desktop: 1,
                    focused: focused.as_ref().map(|s| s == surface).unwrap_or(false),
                    minimized: meta.map(|m| m.minimized).unwrap_or(false),
                    snap: meta.and_then(|m| m.snap),
                })
            })
            .collect()
    }

    pub fn handle_ipc_request(&mut self, req: IpcRequest) -> IpcResponse {
        match req.call {
            IpcMethod::Ping => IpcResponse::ok(
                req.id,
                json!({
                    "pong": true,
                    "compositor": "vexel-wm",
                    "backend": "winit-gles",
                    "version": env!("CARGO_PKG_VERSION"),
                }),
            ),
            IpcMethod::GetStats => {
                let stats = SystemStats {
                    wm_pss_kib: read_self_pss_kib(),
                    active_theme: self.theme.meta.id.clone(),
                    ui_scale: self.theme.typography.ui_scale,
                    window_count: self.space.elements().count(),
                };
                IpcResponse::ok(req.id, serde_json::to_value(stats).unwrap())
            }
            IpcMethod::ListWindows => {
                IpcResponse::ok(req.id, serde_json::to_value(self.list_window_infos()).unwrap())
            }
            IpcMethod::SetTheme { name } => match self.load_theme(&name) {
                Ok(display_name) => {
                    info!(theme = %name, "switched active theme via IPC");
                    IpcResponse::ok(req.id, json!({ "theme": name, "name": display_name }))
                }
                Err(msg) => IpcResponse::err(req.id, -32602, msg),
            },
            IpcMethod::SetScale { scale } => {
                if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                    return IpcResponse::err(req.id, -32602, "scale must be between 0.5 and 3.0");
                }
                self.theme.typography.ui_scale = scale;
                self.config.ui_scale = Some(scale);
                info!(scale, "updated ui_scale via IPC");
                IpcResponse::ok(
                    req.id,
                    json!({
                        "ui_scale": scale,
                        "taskbar_height": self.theme.scaled_taskbar_height(),
                        "titlebar_height": self.theme.scaled_titlebar_height(),
                    }),
                )
            }
            IpcMethod::SnapFocused { zone } => {
                if let Some(win) = self.focused_window() {
                    self.snap_window(&win, zone);
                    IpcResponse::ok(req.id, json!({ "snapped": true, "zone": zone }))
                } else {
                    IpcResponse::err(req.id, -32001, "no focused window")
                }
            }
            IpcMethod::Reload => match self.reload_config_and_theme() {
                Ok(()) => IpcResponse::ok(
                    req.id,
                    json!({
                        "reloaded": true,
                        "theme": self.theme.meta.id,
                        "ui_scale": self.theme.typography.ui_scale,
                        "keybinds": self.config.keybinds.len(),
                    }),
                ),
                Err(msg) => IpcResponse::err(req.id, -32000, msg),
            },
        }
    }

    pub fn register_new_window(&mut self, surface: ToplevelSurface) {
        let key = surface.wl_surface().id().protocol_id();
        let id = self.next_window_id;
        self.next_window_id += 1;

        self.window_meta.insert(
            key,
            WindowMeta {
                id,
                ssd: true,
                snap: None,
                saved_geometry: None,
                minimized: false,
            },
        );

        let tb_h = self.theme.scaled_titlebar_height().max(26) as i32;
        let window = Window::new_wayland_window(surface);
        let offset = (self.cascade_step % 8) * 34;
        self.cascade_step += 1;
        let loc = Point::from((48 + offset, tb_h + 36 + offset));

        self.space.map_element(window.clone(), loc, true);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.focus_window(&window, serial);
    }

    pub fn handle_xdg_commit(&mut self, surface: &WlSurface) {
        if let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t.wl_surface() == surface).unwrap_or(false))
            .cloned()
        {
            let initial_configure_sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|d| d.lock().unwrap().initial_configure_sent)
                    .unwrap_or(false)
            });

            if !initial_configure_sent {
                if let Some(toplevel) = window.toplevel() {
                    toplevel.send_configure();
                }
            }

            let _ = with_states(surface, |states| {
                let _guard = states.cached_state.get::<SurfaceCachedState>();
            });
        }
    }
}

pub fn read_self_pss_kib() -> u64 {
    let Ok(content) = fs::read_to_string("/proc/self/smaps_rollup") else {
        return 0;
    };
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Pss:") {
            if let Some(val) = rest.split_whitespace().next() {
                if let Ok(kib) = val.parse::<u64>() {
                    return kib;
                }
            }
        }
    }
    0
}

pub fn parse_hex_rgba(hex: &str) -> Option<[f32; 4]> {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&h[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&h[4..6], 16).ok()? as f32 / 255.0;
    Some([r, g, b, 1.0])
}

pub fn new_client_state() -> Arc<ClientState> {
    Arc::new(ClientState::default())
}
