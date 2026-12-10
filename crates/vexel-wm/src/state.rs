use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use serde_json::json;
use smithay::{
    backend::renderer::element::memory::MemoryRenderBuffer,
    desktop::{layer_map_for_output, PopupManager, Space, Window, WindowSurfaceType},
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
        fractional_scale::{with_fractional_scale, FractionalScaleManagerState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::{
                decoration::XdgDecorationState, SurfaceCachedState, ToplevelSurface, XdgShellState,
                XdgToplevelSurfaceData,
            },
        },
        shm::ShmState,
        viewporter::ViewporterState,
    },
};
use tracing::{info, warn};
use vexel_protocol::{
    IpcMethod, IpcRequest, IpcResponse, SnapZone, SystemStats, Theme, VexelConfig, WindowInfo,
};
use vexel_ui::TextEngine;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleCacheKey {
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub focused: bool,
    pub theme_id: String,
    pub scale_milli: u32,
}

pub struct TitlebarTextCache {
    pub key: TitleCacheKey,
    pub buffer: MemoryRenderBuffer,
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
    pub layer_shell_state: WlrLayerShellState,
    #[allow(dead_code)]
    pub fractional_scale_manager_state: FractionalScaleManagerState,
    #[allow(dead_code)]
    pub viewporter_state: ViewporterState,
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
    pub auto_spawn_shell: bool,

    pub text_engine: TextEngine,
    pub title_cache: HashMap<u32, TitlebarTextCache>,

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
        auto_spawn_shell: bool,
    ) -> Self {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let fractional_scale_manager_state = FractionalScaleManagerState::new::<Self>(&dh);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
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
            layer_shell_state,
            fractional_scale_manager_state,
            viewporter_state,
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
            auto_spawn_shell,
            text_engine: TextEngine::new(),
            title_cache: HashMap::new(),
            snap_preview: None,
            last_titlebar_click: None,
            next_window_id: 1,
            cascade_step: 0,
            window_meta: HashMap::new(),
        }
    }

    pub fn output_scale_f64(&self) -> f64 {
        (self.theme.typography.ui_scale as f64).clamp(0.5, 3.0)
    }

    /// Applies a new fractional scale to the output, all Wayland client surfaces, and layer-shell panels.
    pub fn apply_output_scale(&mut self, scale: f32) {
        let clamped = scale.clamp(0.5, 3.0);
        self.theme.typography.ui_scale = clamped;
        self.config.ui_scale = Some(clamped);
        self.title_cache.clear();

        let scale_f64 = clamped as f64;
        if let Some(output) = self.output.clone() {
            output.change_current_state(
                None,
                None,
                Some(smithay::output::Scale::Fractional(scale_f64)),
                None,
            );
            if let Some(geo) = self.space.output_geometry(&output) {
                self.output_size = geo.size;
            }
            let mut map = layer_map_for_output(&output);
            map.arrange();
            for layer in map.layers() {
                with_states(layer.wl_surface(), |states| {
                    with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
                });
                layer.layer_surface().send_pending_configure();
            }
        }

        // Notify every open window's wl_surface of the new preferred fractional scale (e.g. foot!)
        for window in self.space.elements() {
            if let Some(toplevel) = window.toplevel() {
                with_states(toplevel.wl_surface(), |states| {
                    with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
                });
            }
        }
    }

    pub fn bg_clear_color(&self) -> [f32; 4] {
        parse_hex_rgba(&self.theme.colors.bg).unwrap_or([0.08, 0.09, 0.12, 1.0])
    }

    /// Returns the usable desktop work area excluding `wlr-layer-shell` exclusive zones (e.g. taskbar).
    pub fn usable_work_area(&self) -> Rectangle<i32, Logical> {
        if let Some(output) = &self.output {
            let map = layer_map_for_output(output);
            let zone = map.non_exclusive_zone();
            if zone.size.w > 0 && zone.size.h > 0 {
                return zone;
            }
        }
        Rectangle::new((0, 0).into(), (self.output_size.w.max(320), self.output_size.h.max(240)).into())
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

    pub fn window_is_minimized(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.minimized)
            .unwrap_or(false)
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

    pub fn window_title_and_app_id(window: &Window) -> (String, String) {
        let Some(toplevel) = window.toplevel() else {
            return (String::new(), String::new());
        };
        with_states(toplevel.wl_surface(), |states| {
            let data = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap());
            match data {
                Some(d) => (
                    d.title.clone().unwrap_or_default(),
                    d.app_id.clone().unwrap_or_default(),
                ),
                None => (String::new(), String::new()),
            }
        })
    }

    pub fn layer_surface_under(
        &self,
        pos: Point<f64, Logical>,
        layers: &[Layer],
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.output.as_ref()?;
        let map = layer_map_for_output(output);
        for &layer_kind in layers {
            for layer in map.layers_on(layer_kind).rev() {
                if let Some(geo) = map.layer_geometry(layer) {
                    if geo.to_f64().contains(pos) {
                        if let Some((surface, loc)) =
                            layer.surface_under(pos - geo.loc.to_f64(), WindowSurfaceType::ALL)
                        {
                            return Some((surface, (loc + geo.loc).to_f64()));
                        }
                    }
                }
            }
        }
        None
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        // 1. Overlay & Top layer surfaces (Quick Launcher, Start Menu, Taskbar)
        if let Some(hit) = self.layer_surface_under(pos, &[Layer::Overlay, Layer::Top]) {
            return Some(hit);
        }

        // 2. Non-minimized windows (front-to-back)
        for window in self.space.elements().rev() {
            if self.window_is_minimized(window) {
                continue;
            }
            if let Some(location) = self.space.element_location(window) {
                if let Some((s, p)) =
                    window.surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                {
                    return Some((s, (p + location).to_f64()));
                }
            }
        }

        // 3. Bottom & Background layer surfaces
        self.layer_surface_under(pos, &[Layer::Bottom, Layer::Background])
    }

    pub fn find_window_by_id(&self, id: u64) -> Option<Window> {
        self.space
            .elements()
            .find(|w| {
                Self::window_key(w)
                    .and_then(|k| self.window_meta.get(&k))
                    .map(|m| m.id == id)
                    .unwrap_or(false)
            })
            .cloned()
    }

    pub fn focused_window(&self) -> Option<Window> {
        let focused_surface = self.seat.get_keyboard()?.current_focus()?;
        self.space
            .elements()
            .find(|w| {
                !self.window_is_minimized(w)
                    && w.toplevel()
                        .map(|t| t.wl_surface() == &focused_surface)
                        .unwrap_or(false)
            })
            .cloned()
    }

    pub fn focus_window(&mut self, window: &Window, serial: Serial) {
        if let Some(key) = Self::window_key(window) {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.minimized = false;
            }
        }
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
                let is_active = !self.window_is_minimized(window)
                    && focused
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
        let area = self.usable_work_area();
        let x = area.loc.x;
        let y = area.loc.y;
        let w = area.size.w.max(320);
        let h = area.size.h.max(240);
        match zone {
            SnapZone::Left => Rectangle::new((x, y).into(), (w / 2, h).into()),
            SnapZone::Right => Rectangle::new((x + w / 2, y).into(), (w - w / 2, h).into()),
            SnapZone::Maximize => Rectangle::new((x, y).into(), (w, h).into()),
            SnapZone::TopLeft => Rectangle::new((x, y).into(), (w / 2, h / 2).into()),
            SnapZone::TopRight => {
                Rectangle::new((x + w / 2, y).into(), (w - w / 2, h / 2).into())
            }
            SnapZone::BottomLeft => {
                Rectangle::new((x, y + h / 2).into(), (w / 2, h - h / 2).into())
            }
            SnapZone::BottomRight => {
                Rectangle::new((x + w / 2, y + h / 2).into(), (w - w / 2, h - h / 2).into())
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
            self.theme.geometry.titlebar_height.max(26) as i32
        } else {
            0
        };
        let bw = self.theme.geometry.border_width.max(1) as i32;

        let target_loc = Point::from((outer.loc.x + bw, outer.loc.y + tb_h + bw));
        let target_size = Size::from((
            (outer.size.w - bw * 2).max(160),
            (outer.size.h - tb_h - bw * 2).max(100),
        ));

        let area = self.usable_work_area();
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

        meta.minimized = false;

        if meta.snap.is_none() {
            if let Some(loc) = self.space.element_location(window) {
                let size = window.geometry().size;
                meta.saved_geometry = Some(Rectangle::new(loc, size));
            }
        }

        if zone == SnapZone::Maximize && meta.snap == Some(SnapZone::Maximize) {
            let restore = meta.saved_geometry.take().unwrap_or_else(|| {
                Rectangle::new(
                    (area.loc.x + 80, area.loc.y + tb_h + 48).into(),
                    ((area.size.w * 2) / 3, (area.size.h * 2) / 3).into(),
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
            self.theme.geometry.titlebar_height.max(26) as i32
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
        if let Some(key) = Self::window_key(window) {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.minimized = true;
            }
        }
        let next = self
            .space
            .elements()
            .rev()
            .find(|w| *w != window && !self.window_is_minimized(w))
            .cloned();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(next_win) = next {
            self.focus_window(&next_win, serial);
        } else if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, None, serial);
            self.refresh_toplevel_activation();
        }
    }

    pub fn show_desktop_toggle(&mut self) {
        let any_visible = self.space.elements().any(|w| !self.window_is_minimized(w));
        if any_visible {
            for meta in self.window_meta.values_mut() {
                meta.minimized = true;
            }
            if let Some(kb) = self.seat.get_keyboard() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                kb.set_focus(self, None, serial);
            }
            self.refresh_toplevel_activation();
        } else {
            for meta in self.window_meta.values_mut() {
                meta.minimized = false;
            }
            if let Some(top) = self.space.elements().last().cloned() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                self.focus_window(&top, serial);
            }
        }
    }

    pub fn close_focused(&mut self) {
        if let Some(win) = self.focused_window() {
            if let Some(toplevel) = win.toplevel() {
                toplevel.send_close();
            }
        }
    }

    pub fn spawn_shell_if_enabled(&self) {
        if !self.auto_spawn_shell {
            return;
        }
        let sibling = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.join("vexel-shell")));

        if let Some(bin) = sibling.filter(|p| p.exists()) {
            match Command::new(&bin)
                .env("WAYLAND_DISPLAY", &self.socket_name)
                .env_remove("DISPLAY")
                .spawn()
            {
                Ok(_) => {
                    info!(path = %bin.display(), "auto-spawned vexel-shell taskbar");
                    return;
                }
                Err(err) => warn!(path = %bin.display(), error = %err, "failed to spawn sibling vexel-shell"),
            }
        }

        if Command::new("vexel-shell")
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env_remove("DISPLAY")
            .spawn()
            .is_ok()
        {
            info!("auto-spawned vexel-shell from PATH");
        } else {
            info!("vexel-shell binary not found — run `cargo build` to enable auto-spawned taskbar");
        }
    }

    pub fn notify_shell(&self, cmd: &str) {
        let sock = vexel_protocol::ipc::default_shell_socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            let _ = writeln!(stream, "{cmd}");
            let _ = stream.flush();
        } else {
            warn!(socket = %sock.display(), cmd, "could not notify vexel-shell");
        }
    }

    pub fn spawn_command(&self, cmd: &str) {
        let mut parts = cmd.split_whitespace();
        let Some(program) = parts.next() else {
            return;
        };
        let args: Vec<&str> = parts.collect();
        match Command::new(program)
            .args(&args)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env_remove("DISPLAY")
            .spawn()
        {
            Ok(_) => info!(command = cmd, wayland_display = %self.socket_name, "spawned Wayland app"),
            Err(err) => warn!(command = cmd, error = %err, "failed to spawn app"),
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
        self.title_cache.clear();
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
        let scale = self.theme.typography.ui_scale;
        self.apply_output_scale(scale);
        Ok(())
    }

    pub fn list_window_infos(&self) -> Vec<WindowInfo> {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        let output_name = self
            .output
            .as_ref()
            .map(|o| o.name())
            .unwrap_or_else(|| "winit-0".to_string());

        let mut list: Vec<WindowInfo> = self
            .space
            .elements()
            .filter_map(|win| {
                let toplevel = win.toplevel()?;
                let surface = toplevel.wl_surface();
                let key = surface.id().protocol_id();
                let meta = self.window_meta.get(&key);
                let (title, app_id) = Self::window_title_and_app_id(win);
                let minimized = meta.map(|m| m.minimized).unwrap_or(false);

                Some(WindowInfo {
                    id: meta.map(|m| m.id).unwrap_or(key as u64),
                    app_id,
                    title,
                    output: output_name.clone(),
                    desktop: 1,
                    focused: !minimized && focused.as_ref().map(|s| s == surface).unwrap_or(false),
                    minimized,
                    snap: meta.and_then(|m| m.snap),
                })
            })
            .collect();

        // Stable taskbar order by window creation ID (like Windows!)
        list.sort_by_key(|w| w.id);
        list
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
            IpcMethod::GetTheme => {
                IpcResponse::ok(req.id, serde_json::to_value(&self.theme).unwrap())
            }
            IpcMethod::ListWindows => {
                IpcResponse::ok(req.id, serde_json::to_value(self.list_window_infos()).unwrap())
            }
            IpcMethod::FocusWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.focus_window(&win, serial);
                    IpcResponse::ok(req.id, json!({ "focused": id }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::MinimizeWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.minimize_window(&win);
                    IpcResponse::ok(req.id, json!({ "minimized": id }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::ToggleWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    let is_min = self.window_is_minimized(&win);
                    let is_focused = self.focused_window().as_ref() == Some(&win);
                    if !is_min && is_focused {
                        self.minimize_window(&win);
                        IpcResponse::ok(req.id, json!({ "id": id, "action": "minimized" }))
                    } else {
                        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                        self.focus_window(&win, serial);
                        IpcResponse::ok(req.id, json!({ "id": id, "action": "focused" }))
                    }
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::CloseWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    if let Some(toplevel) = win.toplevel() {
                        toplevel.send_close();
                    }
                    IpcResponse::ok(req.id, json!({ "closed": id }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::ShowDesktop => {
                self.show_desktop_toggle();
                IpcResponse::ok(req.id, json!({ "ok": true }))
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
                self.apply_output_scale(scale);
                info!(scale, "updated fractional output & UI scale via IPC");
                IpcResponse::ok(
                    req.id,
                    json!({
                        "ui_scale": scale,
                        "logical_width": self.output_size.w,
                        "logical_height": self.output_size.h,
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
            IpcMethod::Spawn { command } => {
                self.spawn_command(&command);
                IpcResponse::ok(req.id, json!({ "spawned": command }))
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

        let area = self.usable_work_area();
        let tb_h = self.theme.geometry.titlebar_height.max(26) as i32;
        let scale_f64 = self.output_scale_f64();
        with_states(surface.wl_surface(), |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
        });
        let window = Window::new_wayland_window(surface);
        let offset = (self.cascade_step % 8) * 34;
        self.cascade_step += 1;
        let loc = Point::from((area.loc.x + 48 + offset, area.loc.y + tb_h + 36 + offset));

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
