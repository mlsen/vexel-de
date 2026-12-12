use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use smithay::{
    backend::renderer::element::{memory::MemoryRenderBuffer, solid::SolidColorBuffer},
    desktop::{layer_map_for_output, PopupManager, Space, Window, WindowSurfaceType},
    input::{
        keyboard::XkbConfig,
        pointer::{CursorIcon, CursorImageStatus},
        Seat, SeatState,
    },
    output::Output,
    reexports::{
        calloop::{LoopHandle, LoopSignal},
        input::{AccelProfile, Device as LibinputDevice},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{with_states, CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufState},
        fractional_scale::{with_fractional_scale, FractionalScaleManagerState},
        idle_inhibit::IdleInhibitManagerState,
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        session_lock::{LockSurface, SessionLockManagerState},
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
    DesktopStateInfo, IpcMethod, IpcRequest, IpcResponse, KeyboardLayoutInfo, LocaleStateInfo,
    NightLightInfo, PointerConfig, SnapZone, SystemStats, Theme, VexelConfig, VrrMode, WindowInfo,
};
use vexel_ui::TextEngine;

use crate::screencopy::{register_screencopy_global, PendingScreencopy};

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
    pub desktop: u8,
    pub sticky: bool,
    pub rules_applied: bool,
    /// Deferred atomic move applied on the exact wl_surface.commit that acks `serial`!
    pub pending_location: Option<(smithay::utils::Serial, Point<i32, Logical>, Instant)>,
    pub last_acked_serial: Option<smithay::utils::Serial>,
}

#[derive(Debug, Clone)]
pub struct AltTabEntry {
    pub id: u64,
    pub title: String,
    pub app_id: String,
    pub minimized: bool,
    pub output: String,
}

#[derive(Debug, Clone)]
pub struct AltTabState {
    pub entries: Vec<AltTabEntry>,
    pub selected: usize,
    pub hold_logo: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitlebarBtn {
    Minimize,
    Maximize,
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleCacheKey {
    pub title: String,
    pub app_id: String,
    pub width: i32,
    pub height: i32,
    pub focused: bool,
    pub snapped: bool,
    pub hover_btn: u8,
    pub pressed_btn: u8,
    pub theme_id: String,
    pub scale_milli: u32,
    /// Quantized (x/16, y/16) position when Frosted Fluent backdrop blur is active, else (0, 0).
    pub blur_pos_q: (i32, i32),
}

#[derive(Default)]
pub struct ActiveSessionLock {
    pub surfaces: HashMap<String, LockSurface>,
}

#[derive(Debug, Clone, Copy)]
pub struct WindowAnim {
    pub start: Instant,
    pub duration_ms: u32,
    pub from_dx: f32,
    pub from_dy: f32,
}

pub struct TitlebarTextCache {
    pub key: TitleCacheKey,
    pub buffer: MemoryRenderBuffer,
}

/// Persistent `SolidColorBuffer` pool per window so Smithay's `OutputDamageTracker` sees
/// stable element `Id`s and `CommitCounter`s across frames (preventing full-window damage
/// on every cursor move or idle frame!).
#[derive(Default)]
pub struct WindowChromeBuffers {
    pub borders: [SolidColorBuffer; 4],
    pub shadows: [SolidColorBuffer; 4],
}

#[derive(Default)]
pub struct SnapPreviewBuffers {
    pub borders: [SolidColorBuffer; 4],
    pub fill: SolidColorBuffer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AltTabCacheKey {
    pub selected: usize,
    pub hold_logo: bool,
    pub theme_id: String,
    pub out_w: i32,
    pub out_h: i32,
    pub multi_output: bool,
    pub thumb_count: usize,
    pub entries: Vec<(u64, String, String, bool, String)>,
}

pub struct AltTabCache {
    pub key: AltTabCacheKey,
    pub buffer: MemoryRenderBuffer,
    pub panel_size: Size<i32, Logical>,
    pub shadows: [SolidColorBuffer; 4],
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WallpaperCacheKey {
    pub width: i32,
    pub height: i32,
    pub theme_id: String,
    pub wallpaper_path: String,
}

pub struct VexelState {
    pub start_time: Instant,
    pub display_handle: DisplayHandle,
    #[allow(dead_code)]
    pub loop_handle: LoopHandle<'static, VexelState>,
    pub loop_signal: LoopSignal,

    pub space: Space<Window>,
    pub outputs: Vec<Output>,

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
    pub dmabuf_state: DmabufState,
    #[allow(dead_code)]
    pub dmabuf_global: Option<DmabufGlobal>,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    #[allow(dead_code)]
    pub cursor_shape_manager_state: CursorShapeManagerState,
    pub session_lock_state: SessionLockManagerState,
    #[allow(dead_code)]
    pub idle_inhibit_state: IdleInhibitManagerState,
    pub seat_state: SeatState<VexelState>,
    pub data_device_state: DataDeviceState,
    pub popups: PopupManager,

    pub seat: Seat<VexelState>,
    pub pointer_location: Point<f64, Logical>,
    pub cursor_status: CursorImageStatus,
    pub wm_cursor_override: Option<CursorIcon>,
    pub modifiers_logo: bool,
    pub modifiers_alt: bool,
    /// Dedicated Super-Tap-on-Release state machine (tap Super -> Start Menu, chords never trigger).
    pub super_tap_armed: bool,
    pub super_tap_pressed_at: Option<Instant>,
    /// Tracks currently pressed keycodes so nested window focus-loss can release stuck modifiers!
    pub pressed_keys: Vec<smithay::input::keyboard::Keycode>,
    /// Tracked libinput devices (DRM/KMS session) so PointerConfig changes apply live.
    pub libinput_devices: Vec<LibinputDevice>,
    /// Night-Light (DRM CRTC Gamma-LUT) & Variable Refresh Rate (VRR) runtime state
    pub night_light_enabled: bool,
    pub night_light_temp_k: u32,
    pub night_light_dirty: bool,
    pub vrr_mode: VrrMode,
    pub vrr_dirty: bool,
    pub last_vrr_active: bool,

    /// Active virtual desktop (1..=desktop_count)
    pub active_desktop: u8,
    pub desktop_count: u8,
    /// Per-output split ratio (0.25..=0.75, default 0.5) for 50/50 Snap-Groups
    pub snap_split_ratio: HashMap<String, f32>,
    pub snap_divider_buf: SolidColorBuffer,
    pub snap_divider_hovered: Option<String>,
    /// Active ext-session-lock-v1 lock (when Some, ONLY lock surfaces are rendered/focused!)
    pub session_lock: Option<ActiveSessionLock>,
    /// Surfaces holding a zwp-idle-inhibit-manager-v1 inhibitor (prevents idle auto-lock!)
    pub idle_inhibitors: Vec<WlSurface>,
    /// Active cubic ease-out micro-animations per window (respects theme.effects.animation_ms)
    pub window_anims: HashMap<u32, WindowAnim>,
    /// Active workspace-switch slide animation `(started, direction_sign)`
    pub desktop_slide_anim: Option<(Instant, i8)>,

    pub config_path: Option<PathBuf>,
    pub config: VexelConfig,
    pub themes_dir: PathBuf,
    pub theme: Theme,
    pub socket_name: String,
    pub auto_spawn_shell: bool,
    /// When true (DRM/KMS session or VEXEL_THEME_SYNC=1), theme changes also sync GTK/Qt/Portal.
    pub apply_host_theme_sync: bool,

    pub text_engine: TextEngine,
    pub title_cache: HashMap<u32, TitlebarTextCache>,
    pub chrome_cache: HashMap<u32, WindowChromeBuffers>,
    pub alt_tab_cache: Option<AltTabCache>,
    pub snap_preview_buffers: SnapPreviewBuffers,
    pub seam_buffers: Vec<SolidColorBuffer>,
    pub wallpaper_cache: HashMap<WallpaperCacheKey, MemoryRenderBuffer>,
    pub blurred_wallpaper_cache: HashMap<WallpaperCacheKey, vexel_ui::Canvas>,

    /// Active Aero-Snap preview target `(output_name, zone)`.
    pub snap_preview: Option<(String, SnapZone)>,
    pub last_titlebar_click: Option<(u32, Instant)>,
    /// Tracks a held left-click on a titlebar button so Close/Max/Min trigger on Release (cancellable!).
    pub pressed_titlebar_btn: Option<(u32, TitlebarBtn)>,
    /// Most-Recently-Used window IDs (index 0 = most recently focused) for Windows-style Alt+Tab.
    pub window_mru: Vec<u64>,
    /// Active Alt+Tab / Super+Tab window switcher overlay state.
    pub alt_tab: Option<AltTabState>,
    /// Live offscreen RGBA thumbnails `(w, h, rgba)` captured when Alt+Tab opens.
    pub alt_tab_thumbs: HashMap<u64, (u32, u32, Vec<u8>)>,
    /// Pending `zwlr-screencopy-v1` frame requests fulfilled on the next render pass.
    pub pending_screencopies: Vec<PendingScreencopy>,

    pub next_window_id: u64,
    pub cascade_step: i32,
    pub window_meta: HashMap<u32, WindowMeta>,
    /// Incremented whenever input, Wayland commits, or WM state mutates visual output.
    pub damage_generation: u64,
    /// Timestamp of last user keyboard/pointer activity for optional Idle Auto-Lock.
    pub last_user_activity: Instant,
    /// When set via `CaptureScreen` IPC, next rendered frame writes a raw RGBA dump to this path.
    pub pending_screenshot: Option<PathBuf>,
    /// Queued VT switch (1..=12) triggered by Ctrl+Alt+F1..F12 on bare-metal DRM/KMS.
    pub pending_vt_switch: Option<i32>,
    /// Active XWayland DISPLAY (e.g. `:0`) managed by `xwayland-satellite` on DRM sessions.
    pub xwayland_display: Option<String>,
    /// Handle to the auto-spawned `vexel-shell` child process so `restart_shell` can hot-swap it.
    pub shell_child: Option<Child>,
    /// Optional dev binary directory (from `VEXEL_BIN_DIR` or `vexel-ctl dev-bin`) checked first for `vexel-*` apps.
    pub dev_bin_dir: Option<PathBuf>,
}

impl VexelState {
    #[allow(clippy::too_many_arguments)]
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
        apply_host_theme_sync: bool,
    ) -> Self {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let fractional_scale_manager_state = FractionalScaleManagerState::new::<Self>(&dh);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let dmabuf_state = DmabufState::new();
        register_screencopy_global(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let cursor_shape_manager_state = CursorShapeManagerState::new::<Self>(&dh);
        let session_lock_state = SessionLockManagerState::new::<Self, _>(&dh, |_| true);
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let desktop_count = config.desktops.clamp(1, 9);
        let night_light_enabled = config.night_light_enabled;
        let night_light_temp_k = config.night_light_temp_k.clamp(2500, 6500);
        let vrr_mode = config.vrr;

        let mut seat = seat_state.new_wl_seat(&dh, "seat0");
        let kb_cfg = &config.input.keyboard;
        let xkb_cfg = XkbConfig {
            rules: "",
            model: kb_cfg.model.as_str(),
            layout: kb_cfg.layout.as_str(),
            variant: kb_cfg.variant.as_str(),
            options: if kb_cfg.options.is_empty() {
                None
            } else {
                Some(kb_cfg.options.clone())
            },
        };
        let delay = kb_cfg.repeat_delay.clamp(100, 1000);
        let rate = kb_cfg.repeat_rate.clamp(5, 100);
        if seat.add_keyboard(xkb_cfg, delay, rate).is_err() {
            warn!(layout = %kb_cfg.layout, "failed to compile configured XKB keymap, falling back to default");
            seat.add_keyboard(XkbConfig::default(), delay, rate)
                .expect("failed to initialize fallback xkb keyboard");
        }
        seat.add_pointer();

        Self {
            start_time: Instant::now(),
            display_handle: dh,
            loop_handle,
            loop_signal,
            space: Space::default(),
            outputs: Vec::new(),
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            layer_shell_state,
            fractional_scale_manager_state,
            viewporter_state,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            output_manager_state,
            cursor_shape_manager_state,
            session_lock_state,
            idle_inhibit_state,
            seat_state,
            data_device_state,
            popups: PopupManager::default(),
            seat,
            pointer_location: Point::from((0.0, 0.0)),
            cursor_status: CursorImageStatus::default_named(),
            wm_cursor_override: None,
            modifiers_logo: false,
            modifiers_alt: false,
            super_tap_armed: false,
            super_tap_pressed_at: None,
            pressed_keys: Vec::new(),
            libinput_devices: Vec::new(),
            night_light_enabled,
            night_light_temp_k,
            night_light_dirty: true,
            vrr_mode,
            vrr_dirty: true,
            last_vrr_active: false,
            active_desktop: 1,
            desktop_count,
            snap_split_ratio: HashMap::new(),
            snap_divider_buf: SolidColorBuffer::default(),
            snap_divider_hovered: None,
            session_lock: None,
            idle_inhibitors: Vec::new(),
            window_anims: HashMap::new(),
            desktop_slide_anim: None,
            config_path,
            config,
            themes_dir,
            theme,
            socket_name,
            auto_spawn_shell,
            apply_host_theme_sync,
            text_engine: TextEngine::new(),
            title_cache: HashMap::new(),
            chrome_cache: HashMap::new(),
            alt_tab_cache: None,
            snap_preview_buffers: SnapPreviewBuffers::default(),
            seam_buffers: Vec::new(),
            wallpaper_cache: HashMap::new(),
            blurred_wallpaper_cache: HashMap::new(),
            snap_preview: None,
            last_titlebar_click: None,
            pressed_titlebar_btn: None,
            window_mru: Vec::new(),
            alt_tab: None,
            alt_tab_thumbs: HashMap::new(),
            pending_screencopies: Vec::new(),
            next_window_id: 1,
            cascade_step: 0,
            window_meta: HashMap::new(),
            damage_generation: 1,
            last_user_activity: Instant::now(),
            pending_screenshot: None,
            pending_vt_switch: None,
            xwayland_display: None,
            shell_child: None,
            dev_bin_dir: std::env::var_os("VEXEL_BIN_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_dir()),
        }
    }

    pub fn mark_dirty(&mut self) {
        self.damage_generation = self.damage_generation.wrapping_add(1);
    }

    // -------------------------------------------------------------------------
    // Multi-Output Helpers
    // -------------------------------------------------------------------------
    pub fn primary_output(&self) -> Option<Output> {
        self.outputs.first().cloned()
    }

    pub fn output_by_name(&self, name: &str) -> Option<Output> {
        self.outputs.iter().find(|o| o.name() == name).cloned()
    }

    pub fn output_at(&self, pos: Point<f64, Logical>) -> Option<Output> {
        let pt = pos.to_i32_round();
        for o in &self.outputs {
            if let Some(geo) = self.space.output_geometry(o) {
                if geo.contains(pt) {
                    return Some(o.clone());
                }
            }
        }
        self.primary_output()
    }

    pub fn active_output(&self) -> Option<Output> {
        self.output_at(self.pointer_location)
    }

    pub fn output_for_window(&self, window: &Window) -> Option<Output> {
        if let Some(loc) = self.space.element_location(window) {
            let size = window.geometry().size;
            let center = Point::from((
                loc.x as f64 + (size.w.max(1) as f64) * 0.5,
                loc.y as f64 + (size.h.max(1) as f64) * 0.5,
            ));
            return self.output_at(center);
        }
        self.primary_output()
    }

    pub fn output_geometry_or_default(&self, output: Option<&Output>) -> Rectangle<i32, Logical> {
        output
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::new((0, 0).into(), (1280, 800).into()))
    }

    /// Global usable desktop work area for a given output, excluding `wlr-layer-shell` exclusive zones.
    pub fn usable_work_area_for(&self, output: Option<&Output>) -> Rectangle<i32, Logical> {
        let Some(out) = output else {
            return Rectangle::new((0, 0).into(), (1280, 800).into());
        };
        let out_geo = self.output_geometry_or_default(Some(out));
        let map = layer_map_for_output(out);
        let zone = map.non_exclusive_zone();
        if zone.size.w > 0 && zone.size.h > 0 {
            Rectangle::new(out_geo.loc + zone.loc, zone.size)
        } else {
            out_geo
        }
    }

    pub fn output_scale_f64(&self) -> f64 {
        (self.theme.typography.ui_scale as f64).clamp(0.5, 3.0)
    }

    /// Re-lays out all outputs side-by-side left-to-right in global Space coordinates.
    pub fn relayout_outputs(&mut self) {
        let mut cursor_x = 0;
        let outputs = self.outputs.clone();
        for out in outputs {
            self.space.map_output(&out, (cursor_x, 0));
            let geo = self.output_geometry_or_default(Some(&out));
            cursor_x += geo.size.w;

            let mut map = layer_map_for_output(&out);
            map.arrange();
            for layer in map.layers() {
                layer.layer_surface().send_pending_configure();
            }
        }
    }

    /// Applies a new fractional scale to all outputs, Wayland client surfaces, and layer-shell panels.
    pub fn apply_output_scale(&mut self, scale: f32) {
        let clamped = scale.clamp(0.5, 3.0);
        self.theme.typography.ui_scale = clamped;
        self.config.ui_scale = Some(clamped);
        self.title_cache.clear();
        self.alt_tab_cache = None;

        let scale_f64 = clamped as f64;
        for output in self.outputs.clone() {
            output.change_current_state(
                None,
                None,
                Some(smithay::output::Scale::Fractional(scale_f64)),
                None,
            );
            let mut map = layer_map_for_output(&output);
            map.arrange();
            for layer in map.layers() {
                with_states(layer.wl_surface(), |states| {
                    with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
                });
                layer.layer_surface().send_pending_configure();
            }
        }
        self.relayout_outputs();

        for window in self.space.elements() {
            if let Some(toplevel) = window.toplevel() {
                with_states(toplevel.wl_surface(), |states| {
                    with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
                });
            }
        }
        self.notify_shell("theme_changed");
    }

    pub fn apply_single_output_scale(&mut self, name: &str, scale: f32) -> bool {
        let clamped = scale.clamp(0.5, 3.0);
        let Some(output) = self.outputs.iter().find(|o| o.name() == name).cloned() else {
            return false;
        };
        self.config.output_scales.insert(name.to_string(), clamped);
        let scale_f64 = clamped as f64;
        output.change_current_state(
            None,
            None,
            Some(smithay::output::Scale::Fractional(scale_f64)),
            None,
        );
        let mut map = layer_map_for_output(&output);
        map.arrange();
        for layer in map.layers() {
            with_states(layer.wl_surface(), |states| {
                with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
            });
            layer.layer_surface().send_pending_configure();
        }
        self.relayout_outputs();
        self.title_cache.clear();
        self.alt_tab_cache = None;
        for window in self.space.elements() {
            if self.output_for_window(window).as_ref().map(|o| o.name()) == Some(name.to_string()) {
                if let Some(toplevel) = window.toplevel() {
                    with_states(toplevel.wl_surface(), |states| {
                        with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
                    });
                }
            }
        }
        true
    }

    pub fn list_output_infos(&self) -> Vec<vexel_protocol::OutputInfo> {
        self.outputs
            .iter()
            .map(|o| {
                let geo = self.output_geometry_or_default(Some(o));
                let mode = o.current_mode();
                let (w, h, refresh) = mode
                    .map(|m| (m.size.w, m.size.h, m.refresh))
                    .unwrap_or((geo.size.w, geo.size.h, 60_000));
                vexel_protocol::OutputInfo {
                    name: o.name(),
                    width: w,
                    height: h,
                    logical_width: geo.size.w,
                    logical_height: geo.size.h,
                    x: geo.loc.x,
                    y: geo.loc.y,
                    scale: o.current_scale().fractional_scale() as f32,
                    refresh_mhz: refresh,
                }
            })
            .collect()
    }

    pub fn is_screen_locked(&self) -> bool {
        if self.session_lock.is_some() {
            return true;
        }
        self.outputs.iter().any(|out| {
            let map = layer_map_for_output(out);
            let locked = map.layers().any(|l| {
                l.layer() == smithay::wayland::shell::wlr_layer::Layer::Overlay
                    && l.namespace() == "vexel-lock"
            });
            locked
        })
    }

    pub fn has_active_idle_inhibitor(&mut self) -> bool {
        self.idle_inhibitors.retain(|s| s.alive());
        !self.idle_inhibitors.is_empty()
    }

    pub fn trigger_window_anim(&mut self, window: &Window, from_dx: f32, from_dy: f32) {
        let ms = self.theme.effects.animation_ms;
        if ms == 0 {
            return;
        }
        if let Some(key) = Self::window_key(window) {
            self.window_anims.insert(
                key,
                WindowAnim {
                    start: Instant::now(),
                    duration_ms: ms.clamp(40, 400),
                    from_dx,
                    from_dy,
                },
            );
        }
    }

    pub fn animation_offset_for(&self, window: &Window) -> Point<i32, Logical> {
        let mut dx = 0.0f32;
        let mut dy = 0.0f32;

        if let Some(key) = Self::window_key(window) {
            if let Some(anim) = self.window_anims.get(&key) {
                let dur = anim.duration_ms.max(1) as f32;
                let t = (anim.start.elapsed().as_secs_f32() * 1000.0 / dur).clamp(0.0, 1.0);
                let inv = 1.0 - t;
                let ease = inv * inv * inv; // cubic ease-out
                dx += anim.from_dx * ease;
                dy += anim.from_dy * ease;
            }
        }

        if let Some((start, dir)) = self.desktop_slide_anim {
            let dur = self.theme.effects.animation_ms.max(1) as f32;
            let t = (start.elapsed().as_secs_f32() * 1000.0 / dur).clamp(0.0, 1.0);
            let inv = 1.0 - t;
            let ease = inv * inv * inv;
            dx += (dir as f32) * 48.0 * ease;
        }

        Point::from((dx.round() as i32, dy.round() as i32))
    }

    pub fn prune_finished_animations(&mut self) -> bool {
        let anim_ms = self.theme.effects.animation_ms;
        if anim_ms == 0 {
            self.window_anims.clear();
            self.desktop_slide_anim = None;
            return false;
        }
        self.window_anims
            .retain(|_, a| a.start.elapsed().as_millis() < a.duration_ms as u128);
        if let Some((start, _)) = self.desktop_slide_anim {
            if start.elapsed().as_millis() >= anim_ms as u128 {
                self.desktop_slide_anim = None;
            }
        }
        !self.window_anims.is_empty() || self.desktop_slide_anim.is_some()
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

    pub fn window_is_minimized(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.minimized)
            .unwrap_or(false)
    }

    pub fn window_snap(&self, window: &Window) -> Option<SnapZone> {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .and_then(|m| m.snap)
    }

    pub fn window_is_snapped(&self, window: &Window) -> bool {
        self.window_snap(window).is_some()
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
        for output in &self.outputs {
            let Some(out_geo) = self.space.output_geometry(output) else {
                continue;
            };
            if !out_geo.to_f64().contains(pos) {
                continue;
            }
            let local_pos = pos - out_geo.loc.to_f64();
            let map = layer_map_for_output(output);
            for &layer_kind in layers {
                for layer in map.layers_on(layer_kind).rev() {
                    if let Some(geo) = map.layer_geometry(layer) {
                        if geo.to_f64().contains(local_pos) {
                            if let Some((surface, loc)) = layer.surface_under(
                                local_pos - geo.loc.to_f64(),
                                WindowSurfaceType::ALL,
                            ) {
                                return Some((
                                    surface,
                                    (loc + geo.loc + out_geo.loc).to_f64(),
                                ));
                            }
                        }
                    }
                }
            }
        }
        None
    }

    pub fn layer_wants_keyboard(&self, surface: &WlSurface) -> bool {
        for output in &self.outputs {
            let map = layer_map_for_output(output);
            let found = map
                .layers()
                .find(|l| l.wl_surface() == surface)
                .map(|l| {
                    !matches!(
                        l.cached_state().keyboard_interactivity,
                        smithay::wayland::shell::wlr_layer::KeyboardInteractivity::None
                    )
                });
            if let Some(res) = found {
                return res;
            }
        }
        false
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if let Some(ref lock) = self.session_lock {
            if let Some(out) = self.output_at(pos) {
                if let Some(lock_surf) = lock.surfaces.get(&out.name()) {
                    let geo = self.output_geometry_or_default(Some(&out));
                    return Some((lock_surf.wl_surface().clone(), geo.loc.to_f64()));
                }
            }
            return None;
        }
        if let Some(hit) = self.layer_surface_under(pos, &[Layer::Overlay, Layer::Top]) {
            return Some(hit);
        }

        for window in self.space.elements().rev() {
            if !self.window_is_visible(window) {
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

        self.layer_surface_under(pos, &[Layer::Bottom, Layer::Background])
    }

    pub fn window_desktop(&self, window: &Window) -> u8 {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.desktop.clamp(1, 9))
            .unwrap_or(1)
    }

    pub fn window_is_sticky(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.sticky)
            .unwrap_or(false)
    }

    pub fn window_is_visible(&self, window: &Window) -> bool {
        !self.window_is_minimized(window)
            && (self.window_is_sticky(window) || self.window_desktop(window) == self.active_desktop)
    }

    pub fn desktop_state_info(&self) -> DesktopStateInfo {
        let mut occupied = Vec::new();
        for w in self.space.elements() {
            if self.window_is_sticky(w) {
                for d in 1..=self.desktop_count {
                    if !occupied.contains(&d) {
                        occupied.push(d);
                    }
                }
            } else {
                let d = self.window_desktop(w);
                if !occupied.contains(&d) {
                    occupied.push(d);
                }
            }
        }
        occupied.sort_unstable();
        DesktopStateInfo {
            active: self.active_desktop,
            count: self.desktop_count,
            occupied,
        }
    }

    pub fn switch_desktop(&mut self, desktop: u8) {
        let target = desktop.clamp(1, 9);
        if target > self.desktop_count {
            self.desktop_count = target;
        }
        if target == self.active_desktop {
            return;
        }
        let dir = if target > self.active_desktop { 1i8 } else { -1i8 };
        self.active_desktop = target;
        if self.theme.effects.animation_ms > 0 {
            self.desktop_slide_anim = Some((Instant::now(), dir));
        }
        self.snap_preview = None;
        self.alt_tab = None;
        self.alt_tab_cache = None;

        // Focus topmost visible window on the new desktop (preferring MRU order)
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let next_win = self
            .window_mru
            .iter()
            .find_map(|&id| {
                let w = self.find_window_by_id(id)?;
                if self.window_is_visible(&w) {
                    Some(w)
                } else {
                    None
                }
            })
            .or_else(|| {
                self.space
                    .elements()
                    .rev()
                    .find(|w| self.window_is_visible(w))
                    .cloned()
            });

        if let Some(win) = next_win {
            self.focus_window(&win, serial);
        } else {
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, None, serial);
            }
            self.refresh_toplevel_activation();
            self.notify_shell("windows_changed");
        }
        self.mark_dirty();
    }

    pub fn switch_desktop_delta(&mut self, delta: i8) {
        let count = self.desktop_count.clamp(1, 9) as i16;
        let cur = self.active_desktop as i16;
        let next = ((cur - 1 + delta as i16).rem_euclid(count) + 1) as u8;
        self.switch_desktop(next);
    }

    pub fn move_window_to_desktop(&mut self, window: &Window, desktop: u8) {
        let target = desktop.clamp(1, 9);
        if target > self.desktop_count {
            self.desktop_count = target;
        }
        let Some(key) = Self::window_key(window) else {
            return;
        };
        if let Some(meta) = self.window_meta.get_mut(&key) {
            meta.desktop = target;
            meta.sticky = false;
        }
        if target != self.active_desktop {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            let next = self
                .space
                .elements()
                .rev()
                .find(|w| *w != window && self.window_is_visible(w))
                .cloned();
            if let Some(win) = next {
                self.focus_window(&win, serial);
            } else if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, None, serial);
                self.refresh_toplevel_activation();
            }
        }
        self.mark_dirty();
        self.notify_shell("windows_changed");
    }

    pub fn toggle_window_sticky(&mut self, window: &Window) {
        let Some(key) = Self::window_key(window) else {
            return;
        };
        if let Some(meta) = self.window_meta.get_mut(&key) {
            meta.sticky = !meta.sticky;
            if !meta.sticky {
                meta.desktop = self.active_desktop;
            }
        }
        self.mark_dirty();
        self.notify_shell("windows_changed");
    }

    pub fn snap_split_ratio_for(&self, output: Option<&Output>) -> f32 {
        output
            .and_then(|o| self.snap_split_ratio.get(&o.name()).copied())
            .unwrap_or(0.5)
            .clamp(0.25, 0.75)
    }

    /// Returns `(divider_x, area_y, area_h, left_window, right_window)` if `output` currently
    /// has a visible Left+Right 50/50 snap pair on the active desktop.
    pub fn snap_group_on_output(
        &self,
        output: &Output,
    ) -> Option<(i32, i32, i32, Window, Window)> {
        let out_name = output.name();
        let mut left_win: Option<Window> = None;
        let mut right_win: Option<Window> = None;
        for w in self.space.elements().rev() {
            if !self.window_is_visible(w) {
                continue;
            }
            if self.output_for_window(w).map(|o| o.name()).as_deref() != Some(out_name.as_str()) {
                continue;
            }
            match self.window_snap(w) {
                Some(SnapZone::Left) if left_win.is_none() => left_win = Some(w.clone()),
                Some(SnapZone::Right) if right_win.is_none() => right_win = Some(w.clone()),
                _ => {}
            }
            if left_win.is_some() && right_win.is_some() {
                break;
            }
        }
        let (lw, rw) = (left_win?, right_win?);
        let area = self.usable_work_area_for(Some(output));
        let ratio = self.snap_split_ratio_for(Some(output));
        let split_w = ((area.size.w as f32) * ratio).round() as i32;
        Some((area.loc.x + split_w, area.loc.y, area.size.h, lw, rw))
    }

    pub fn set_snap_split_ratio(&mut self, output_name: &str, ratio: f32) {
        let clamped = ratio.clamp(0.25, 0.75);
        self.snap_split_ratio.insert(output_name.to_string(), clamped);
        let Some(output) = self.output_by_name(output_name) else {
            return;
        };
        let to_update: Vec<(Window, SnapZone)> = self
            .space
            .elements()
            .filter(|w| {
                self.window_is_visible(w)
                    && self.output_for_window(w).map(|o| o.name()).as_deref() == Some(output_name)
            })
            .filter_map(|w| {
                let z = self.window_snap(w)?;
                if matches!(
                    z,
                    SnapZone::Left
                        | SnapZone::Right
                        | SnapZone::TopLeft
                        | SnapZone::TopRight
                        | SnapZone::BottomLeft
                        | SnapZone::BottomRight
                ) {
                    Some((w.clone(), z))
                } else {
                    None
                }
            })
            .collect();
        for (win, zone) in to_update {
            self.snap_window_on_output(&win, Some(&output), zone);
        }
        self.mark_dirty();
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
                self.window_is_visible(w)
                    && w.toplevel()
                        .map(|t| t.wl_surface() == &focused_surface)
                        .unwrap_or(false)
            })
            .cloned()
    }

    pub fn focus_window(&mut self, window: &Window, serial: Serial) {
        if let Some(key) = Self::window_key(window) {
            let mut target_desktop = None;
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.minimized = false;
                if !meta.sticky && meta.desktop != self.active_desktop {
                    target_desktop = Some(meta.desktop.clamp(1, 9));
                }
                let wid = meta.id;
                self.window_mru.retain(|&id| id != wid);
                self.window_mru.insert(0, wid);
            }
            if let Some(d) = target_desktop {
                self.active_desktop = d;
            }
        }
        self.space.raise_element(window, true);
        if let Some(toplevel) = window.toplevel() {
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, Some(toplevel.wl_surface().clone()), serial);
            }
        }
        self.refresh_toplevel_activation();
        self.notify_shell("windows_changed");
    }

    pub fn open_or_step_alt_tab(&mut self, reverse: bool, hold_logo: bool) {
        if let Some(ref mut at) = self.alt_tab {
            let len = at.entries.len();
            if len > 0 {
                at.selected = if reverse {
                    (at.selected + len - 1) % len
                } else {
                    (at.selected + 1) % len
                };
            }
            self.mark_dirty();
            return;
        }

        let mut infos = self.list_window_infos();
        if infos.is_empty() {
            return;
        }

        // Sort strictly by MRU order (most recently focused first, then remaining by id)
        let mru = &self.window_mru;
        infos.sort_by_key(|w| {
            mru.iter()
                .position(|&id| id == w.id)
                .unwrap_or(usize::MAX)
        });

        let entries: Vec<AltTabEntry> = infos
            .into_iter()
            .map(|w| AltTabEntry {
                id: w.id,
                title: if !w.title.is_empty() {
                    w.title
                } else if !w.app_id.is_empty() {
                    w.app_id.clone()
                } else {
                    "VEXEL Window".to_string()
                },
                app_id: w.app_id,
                minimized: w.minimized,
                output: w.output,
            })
            .collect();

        let len = entries.len();
        let selected = if len <= 1 {
            0
        } else if reverse {
            len - 1
        } else {
            1
        };

        self.alt_tab = Some(AltTabState {
            entries,
            selected,
            hold_logo,
        });
        self.mark_dirty();
    }

    pub fn commit_alt_tab(&mut self, serial: Serial) {
        self.alt_tab_cache = None;
        self.alt_tab_thumbs.clear();
        if let Some(at) = self.alt_tab.take() {
            if let Some(entry) = at.entries.get(at.selected) {
                if let Some(win) = self.find_window_by_id(entry.id) {
                    self.focus_window(&win, serial);
                }
            }
            self.mark_dirty();
        }
    }

    pub fn cancel_alt_tab(&mut self) {
        self.alt_tab_cache = None;
        self.alt_tab_thumbs.clear();
        if self.alt_tab.take().is_some() {
            self.mark_dirty();
        }
    }

    pub fn take_screencopies_for(&mut self, output_name: &str) -> Vec<PendingScreencopy> {
        let mut matched = Vec::new();
        let mut remaining = Vec::new();
        for req in self.pending_screencopies.drain(..) {
            if req.output_name == output_name || req.output_name == "unknown" {
                matched.push(req);
            } else {
                remaining.push(req);
            }
        }
        self.pending_screencopies = remaining;
        matched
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

    pub fn detect_edge_snap(&self, loc: Point<f64, Logical>) -> Option<(String, SnapZone)> {
        let output = self.output_at(loc)?;
        let area = self.usable_work_area_for(Some(&output));
        let lx = loc.x - area.loc.x as f64;
        let ly = loc.y - area.loc.y as f64;
        let w = area.size.w as f64;
        let h = area.size.h as f64;
        let edge = 20.0;
        let corner = 84.0;

        let zone = if (lx <= edge && ly <= corner) || (ly <= edge && lx <= corner) {
            Some(SnapZone::TopLeft)
        } else if (lx >= w - edge && ly <= corner) || (ly <= edge && lx >= w - corner) {
            Some(SnapZone::TopRight)
        } else if lx <= edge && ly >= h - corner {
            Some(SnapZone::BottomLeft)
        } else if lx >= w - edge && ly >= h - corner {
            Some(SnapZone::BottomRight)
        } else if ly <= edge {
            Some(SnapZone::Maximize)
        } else if lx <= edge {
            Some(SnapZone::Left)
        } else if lx >= w - edge {
            Some(SnapZone::Right)
        } else {
            None
        };

        zone.map(|z| (output.name(), z))
    }

    pub fn snap_zone_outer_rect_for(
        &self,
        output: Option<&Output>,
        zone: SnapZone,
    ) -> Rectangle<i32, Logical> {
        let area = self.usable_work_area_for(output);
        let x = area.loc.x;
        let y = area.loc.y;
        let w = area.size.w.max(320);
        let h = area.size.h.max(240);
        let ratio = self.snap_split_ratio_for(output);
        let left_w = ((w as f32) * ratio).round().clamp(160.0, (w - 160).max(160) as f32) as i32;
        let right_w = (w - left_w).max(160);
        match zone {
            SnapZone::Left => Rectangle::new((x, y).into(), (left_w, h).into()),
            SnapZone::Right => Rectangle::new((x + left_w, y).into(), (right_w, h).into()),
            SnapZone::Maximize => Rectangle::new((x, y).into(), (w, h).into()),
            SnapZone::TopLeft => Rectangle::new((x, y).into(), (left_w, h / 2).into()),
            SnapZone::TopRight => {
                Rectangle::new((x + left_w, y).into(), (right_w, h / 2).into())
            }
            SnapZone::BottomLeft => {
                Rectangle::new((x, y + h / 2).into(), (left_w, h - h / 2).into())
            }
            SnapZone::BottomRight => {
                Rectangle::new((x + left_w, y + h / 2).into(), (right_w, h - h / 2).into())
            }
        }
    }

    pub fn snap_window(&mut self, window: &Window, zone: SnapZone) {
        let out = self.output_for_window(window);
        self.snap_window_on_output(window, out.as_ref(), zone);
    }

    pub fn snap_window_on_output(
        &mut self,
        window: &Window,
        output: Option<&Output>,
        zone: SnapZone,
    ) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let key = toplevel.wl_surface().id().protocol_id();
        let outer = self.snap_zone_outer_rect_for(output, zone);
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

        let area = self.usable_work_area_for(output);
        let meta = self.window_meta.entry(key).or_insert_with(|| {
            let id = self.next_window_id;
            self.next_window_id += 1;
            WindowMeta {
                id,
                ssd: true,
                snap: None,
                saved_geometry: None,
                minimized: false,
                desktop: self.active_desktop,
                sticky: false,
                rules_applied: false,
                pending_location: None,
                last_acked_serial: None,
            }
        });

        meta.minimized = false;
        let current_size = window.geometry().size;

        if meta.snap.is_none() {
            if let Some(loc) = self.space.element_location(window) {
                meta.saved_geometry = Some(Rectangle::new(loc, current_size));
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
            let serial = toplevel.send_configure();
            if current_size != restore.size {
                meta.pending_location = Some((serial, restore.loc, Instant::now()));
            } else {
                meta.pending_location = None;
                self.space.map_element(window.clone(), restore.loc, true);
            }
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
        let serial = toplevel.send_configure();
        if current_size != target_size {
            meta.pending_location = Some((serial, target_loc, Instant::now()));
        } else {
            meta.pending_location = None;
            self.space.map_element(window.clone(), target_loc, true);
        }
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
        let out = self.output_at(pointer_loc);
        let out_top = self.output_geometry_or_default(out.as_ref()).loc.y;

        let saved = self.window_meta.get_mut(&key).and_then(|meta| {
            meta.pending_location = None;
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

            let new_x = pointer_loc.x.round() as i32 - restore_size.w / 2;
            let new_y = (pointer_loc.y.round() as i32 + tb_h / 2).max(out_top + tb_h + 2);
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
            .find(|w| *w != window && self.window_is_visible(w))
            .cloned();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(next_win) = next {
            self.focus_window(&next_win, serial);
        } else if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, None, serial);
            self.refresh_toplevel_activation();
            self.notify_shell("windows_changed");
        }
    }

    pub fn show_desktop_toggle(&mut self) {
        let active = self.active_desktop;
        let any_visible = self.space.elements().any(|w| self.window_is_visible(w));
        if any_visible {
            for meta in self.window_meta.values_mut() {
                if meta.sticky || meta.desktop == active {
                    meta.minimized = true;
                }
            }
            if let Some(kb) = self.seat.get_keyboard() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                kb.set_focus(self, None, serial);
            }
            self.refresh_toplevel_activation();
            self.notify_shell("windows_changed");
        } else {
            for meta in self.window_meta.values_mut() {
                if meta.sticky || meta.desktop == active {
                    meta.minimized = false;
                }
            }
            let top = self
                .space
                .elements()
                .rev()
                .find(|w| self.window_is_visible(w))
                .cloned();
            if let Some(top) = top {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                self.focus_window(&top, serial);
            }
        }
    }

    pub fn close_focused(&mut self) {
        if let Some(win) = self.focused_window() {
            if let Some(toplevel) = win.toplevel() {
                toplevel.send_close();
                let _ = self.display_handle.flush_clients();
            }
        }
    }

    pub fn resolve_first_party_bin(&self, program: &str) -> PathBuf {
        if let Some(ref dev_dir) = self.dev_bin_dir {
            let candidate = dev_dir.join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
        if let Some(sibling) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.join(program)))
            .filter(|p| p.is_file())
        {
            return sibling;
        }
        PathBuf::from(program)
    }

    fn apply_session_env(&self, cmd: &mut Command) {
        cmd.env("WAYLAND_DISPLAY", &self.socket_name);
        if let Some(ref disp) = self.xwayland_display {
            cmd.env("DISPLAY", disp);
        } else {
            cmd.env_remove("DISPLAY");
        }
    }

    fn spawn_shell_process(&mut self, override_bin: Option<&str>) -> Result<String, String> {
        // Terminate any previously tracked shell process before launching the replacement
        if let Some(mut old) = self.shell_child.take() {
            let _ = old.kill();
            let _ = old.wait();
        }

        let bin = match override_bin {
            Some(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
            _ => self.resolve_first_party_bin("vexel-shell"),
        };

        let mut cmd = Command::new(&bin);
        self.apply_session_env(&mut cmd);
        match cmd.spawn() {
            Ok(child) => {
                let resolved = bin.display().to_string();
                info!(path = %resolved, pid = child.id(), "spawned vexel-shell");
                self.shell_child = Some(child);
                Ok(resolved)
            }
            Err(err) => {
                warn!(path = %bin.display(), error = %err, "failed to spawn vexel-shell");
                Err(format!("failed to spawn {}: {err}", bin.display()))
            }
        }
    }

    pub fn spawn_shell_if_enabled(&mut self) {
        if self.apply_host_theme_sync {
            self.bootstrap_session_daemons();
        }
        if !self.auto_spawn_shell {
            return;
        }
        if let Err(err) = self.spawn_shell_process(None) {
            info!(error = %err, "vexel-shell binary not found — run `cargo build` to enable auto-spawned taskbar");
        }
    }

    pub fn restart_shell(&mut self, override_bin: Option<&str>) -> Result<String, String> {
        self.spawn_shell_process(override_bin)
    }

    fn pick_free_x11_display() -> String {
        for n in 0..16 {
            let sock = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
            if !sock.exists() {
                return format!(":{n}");
            }
        }
        ":0".to_string()
    }

    fn bootstrap_session_daemons(&mut self) {
        std::env::set_var("XDG_CURRENT_DESKTOP", "VEXEL");
        std::env::set_var("XDG_SESSION_TYPE", "wayland");

        // 1. Auto-start xwayland-satellite first so DISPLAY can be exported to D-Bus/systemd & apps
        let x_disp = Self::pick_free_x11_display();
        if Command::new("xwayland-satellite")
            .arg(&x_disp)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .spawn()
            .is_ok()
        {
            std::env::set_var("DISPLAY", &x_disp);
            self.xwayland_display = Some(x_disp.clone());
            info!(display = %x_disp, "auto-started xwayland-satellite bridge");
        }

        // 2. Export Wayland (+ XWayland) session variables to systemd/D-Bus for xdg-desktop-portal
        let mut dbus_args = vec![
            "--systemd",
            "WAYLAND_DISPLAY",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_TYPE",
            "VEXEL_SESSION_BACKEND",
        ];
        if self.xwayland_display.is_some() {
            dbus_args.push("DISPLAY");
        }
        let mut dbus_cmd = Command::new("dbus-update-activation-environment");
        dbus_cmd.args(&dbus_args);
        self.apply_session_env(&mut dbus_cmd);
        let _ = dbus_cmd.spawn();

        // 3. Auto-start native PolicyKit agent (dev_bin_dir -> sibling -> PATH)
        let polkit_bin = self.resolve_first_party_bin("vexel-polkit");
        let mut polkit_cmd = Command::new(&polkit_bin);
        self.apply_session_env(&mut polkit_cmd);
        if polkit_cmd.spawn().is_ok() {
            info!(bin = %polkit_bin.display(), "auto-started vexel-polkit authentication agent");
        }
    }

    pub fn notify_shell(&self, cmd: &str) {
        let sock = vexel_protocol::ipc::default_shell_socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            let _ = stream.set_nonblocking(true);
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
        // Resolve first-party VEXEL binaries via dev_bin_dir -> sibling -> PATH
        let resolved = if program.starts_with("vexel-") {
            self.resolve_first_party_bin(program)
        } else {
            PathBuf::from(program)
        };
        let mut command = Command::new(&resolved);
        command.args(&args);
        self.apply_session_env(&mut command);
        if let Some(ref loc) = self.config.locale {
            let trimmed = loc.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
                command.env("VEXEL_LOCALE", trimmed);
            } else {
                command.env_remove("VEXEL_LOCALE");
            }
        } else {
            command.env_remove("VEXEL_LOCALE");
        }
        match command.spawn()
        {
            Ok(_) => info!(command = cmd, resolved = %resolved.display(), wayland_display = %self.socket_name, "spawned Wayland app"),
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
        self.alt_tab_cache = None;
        self.spawn_theme_sync();
        self.notify_shell("theme_changed");
        Ok(display_name)
    }

    /// Runs GTK/Qt/Portal theme sync on a detached background thread so theme switches stay instant.
    pub fn spawn_theme_sync(&self) {
        let theme = self.theme.clone();
        let apply_host = self.apply_host_theme_sync;
        let _ = std::thread::Builder::new()
            .name("vexel-theme-sync".into())
            .spawn(move || match vexel_protocol::sync_theme_to_system(&theme, apply_host) {
                Ok(report) => info!(
                    theme = %report.theme_id,
                    host_applied = report.host_applied,
                    portal_synced = report.portal_synced,
                    files = report.written_files.len(),
                    "synced VEXEL theme tokens"
                ),
                Err(err) => warn!(error = %err, "theme sync failed"),
            });
    }

    pub fn apply_pointer_config_to_device(cfg: &PointerConfig, device: &mut LibinputDevice) {
        if device.config_tap_finger_count() > 0 {
            let _ = device.config_tap_set_enabled(cfg.tap_to_click);
        }
        if device.config_scroll_has_natural_scroll() {
            let _ = device.config_scroll_set_natural_scroll_enabled(cfg.natural_scroll);
        }
        if device.config_accel_is_available() {
            let profile = if cfg.flat_accel {
                AccelProfile::Flat
            } else {
                AccelProfile::Adaptive
            };
            let _ = device.config_accel_set_profile(profile);
            let _ = device.config_accel_set_speed(cfg.accel_speed.clamp(-1.0, 1.0));
        }
    }

    pub fn apply_input_config(&mut self) {
        let kb_cfg = self.config.input.keyboard.clone();
        let delay = kb_cfg.repeat_delay.clamp(100, 1000);
        let rate = kb_cfg.repeat_rate.clamp(5, 100);
        if let Some(kb) = self.seat.get_keyboard() {
            let xkb_cfg = XkbConfig {
                rules: "",
                model: kb_cfg.model.as_str(),
                layout: kb_cfg.layout.as_str(),
                variant: kb_cfg.variant.as_str(),
                options: if kb_cfg.options.is_empty() {
                    None
                } else {
                    Some(kb_cfg.options.clone())
                },
            };
            if let Err(err) = kb.set_xkb_config(self, xkb_cfg) {
                warn!(layout = %kb_cfg.layout, error = ?err, "failed to apply XKB layout config");
            }
            kb.change_repeat_info(rate, delay);
        }
        let ptr_cfg = self.config.input.pointer.clone();
        for dev in &mut self.libinput_devices {
            Self::apply_pointer_config_to_device(&ptr_cfg, dev);
        }
        self.notify_shell("layout_changed");
    }

    pub fn keyboard_layout_info(&mut self) -> KeyboardLayoutInfo {
        let configured: Vec<String> = self
            .config
            .input
            .keyboard
            .layout
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let (active_idx, xkb_names) = if let Some(kb) = self.seat.get_keyboard() {
            kb.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().unwrap();
                let active = xkb.active_layout().0 as usize;
                let names: Vec<String> = xkb
                    .layouts()
                    .map(|l| xkb.layout_name(l).to_string())
                    .collect();
                (active, names)
            })
        } else {
            (0, Vec::new())
        };

        let layouts = if !configured.is_empty() {
            configured
        } else if !xkb_names.is_empty() {
            xkb_names
        } else {
            vec!["us".to_string()]
        };
        let active_index = active_idx.min(layouts.len().saturating_sub(1));
        let active_short = layouts
            .get(active_index)
            .map(|s| {
                let code: String = s
                    .chars()
                    .filter(|c| c.is_ascii_alphabetic())
                    .take(2)
                    .collect::<String>()
                    .to_ascii_uppercase();
                if code.is_empty() { "US".to_string() } else { code }
            })
            .unwrap_or_else(|| "US".to_string());

        KeyboardLayoutInfo {
            layouts,
            active_index,
            active_short,
        }
    }

    pub fn switch_keyboard_layout(&mut self) -> KeyboardLayoutInfo {
        if let Some(kb) = self.seat.get_keyboard() {
            kb.with_xkb_state(self, |mut ctx| {
                ctx.cycle_next_layout();
            });
        }
        let info = self.keyboard_layout_info();
        info!(layout = %info.active_short, index = info.active_index, "switched XKB keyboard layout");
        self.notify_shell("layout_changed");
        self.mark_dirty();
        info
    }

    pub fn night_light_info(&self) -> NightLightInfo {
        NightLightInfo {
            enabled: self.night_light_enabled,
            temp_k: self.night_light_temp_k,
            vrr: self.vrr_mode,
        }
    }

    pub fn set_night_light(&mut self, enabled: bool, temp_k: Option<u32>) -> NightLightInfo {
        self.night_light_enabled = enabled;
        if let Some(k) = temp_k {
            self.night_light_temp_k = k.clamp(2500, 6500);
        }
        self.night_light_dirty = true;
        self.notify_shell("nightlight_changed");
        self.mark_dirty();
        self.night_light_info()
    }

    pub fn set_vrr_mode(&mut self, mode: VrrMode) -> NightLightInfo {
        self.vrr_mode = mode;
        self.vrr_dirty = true;
        self.mark_dirty();
        self.night_light_info()
    }

    pub fn desired_vrr_enabled(&self) -> bool {
        match self.vrr_mode {
            VrrMode::Off => false,
            VrrMode::Always => true,
            VrrMode::OnDemand => self.window_meta.values().any(|m| {
                !m.minimized && m.snap == Some(SnapZone::Maximize) && m.desktop == self.active_desktop
            }),
        }
    }

    pub fn reload_config_and_theme(&mut self) -> Result<(), String> {
        // Prefer ~/.config/vexel/vexel.kdl if the user saved one via vexel-settings!
        if let Ok(home) = std::env::var("HOME") {
            let user_cfg = PathBuf::from(home).join(".config/vexel/vexel.kdl");
            if user_cfg.exists() {
                self.config_path = Some(user_cfg);
            }
        }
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
        let scale = self.config.ui_scale.unwrap_or(self.theme.typography.ui_scale);
        self.apply_output_scale(scale);
        let overrides: Vec<(String, f32)> = self
            .config
            .output_scales
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        for (name, out_scale) in overrides {
            let _ = self.apply_single_output_scale(&name, out_scale);
        }
        self.wallpaper_cache.clear();
        self.blurred_wallpaper_cache.clear();
        self.desktop_count = self.config.desktops.clamp(1, 9).max(self.active_desktop);
        self.night_light_enabled = self.config.night_light_enabled;
        self.night_light_temp_k = self.config.night_light_temp_k.clamp(2500, 6500);
        self.night_light_dirty = true;
        self.vrr_mode = self.config.vrr;
        self.vrr_dirty = true;
        let loc_spec = self.config.locale.as_deref().unwrap_or("auto");
        vexel_i18n::set_locale(loc_spec);
        self.apply_input_config();
        self.notify_shell("reload_config");
        self.notify_shell(&format!("locale_changed {}", vexel_i18n::configured_locale()));
        self.mark_dirty();
        Ok(())
    }

    pub fn touch_activity(&mut self) {
        self.last_user_activity = Instant::now();
    }

    pub fn check_idle_lock(&mut self) {
        let Some(secs) = self.config.idle_lock_secs.filter(|&s| s >= 15) else {
            return;
        };
        if self.is_screen_locked() || self.has_active_idle_inhibitor() {
            self.last_user_activity = Instant::now();
            return;
        }
        if self.last_user_activity.elapsed() >= std::time::Duration::from_secs(secs) {
            info!(idle_secs = secs, "idle timeout reached — launching vexel-lock");
            self.last_user_activity = Instant::now();
            self.spawn_command("vexel-lock");
        }
    }

    pub fn list_window_infos(&self) -> Vec<WindowInfo> {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());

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
                let output_name = self
                    .output_for_window(win)
                    .map(|o| o.name())
                    .unwrap_or_else(|| "winit-0".to_string());

                Some(WindowInfo {
                    id: meta.map(|m| m.id).unwrap_or(key as u64),
                    app_id,
                    title,
                    output: output_name,
                    desktop: meta.map(|m| m.desktop.clamp(1, 9)).unwrap_or(1),
                    focused: !minimized && focused.as_ref().map(|s| s == surface).unwrap_or(false),
                    minimized,
                    sticky: meta.map(|m| m.sticky).unwrap_or(false),
                    snap: meta.and_then(|m| m.snap),
                })
            })
            .collect();

        list.sort_by_key(|w| w.id);
        list
    }

    pub fn handle_ipc_request(&mut self, req: IpcRequest) -> IpcResponse {
        if !matches!(
            req.call,
            IpcMethod::Ping
                | IpcMethod::GetStats
                | IpcMethod::GetTheme
                | IpcMethod::ListWindows
                | IpcMethod::ListOutputs
                | IpcMethod::GetDesktops
                | IpcMethod::GetKeyboardLayout
                | IpcMethod::GetNightLight
                | IpcMethod::GetLocale
        ) {
            self.mark_dirty();
        }
        match req.call {
            IpcMethod::Ping => IpcResponse::ok(
                req.id,
                json!({
                    "pong": true,
                    "compositor": "vexel-wm",
                    "outputs": self.outputs.iter().map(|o| o.name()).collect::<Vec<_>>(),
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
            IpcMethod::ListOutputs => {
                IpcResponse::ok(req.id, serde_json::to_value(self.list_output_infos()).unwrap())
            }
            IpcMethod::GetDesktops => {
                IpcResponse::ok(req.id, serde_json::to_value(self.desktop_state_info()).unwrap())
            }
            IpcMethod::SwitchDesktop { desktop } => {
                self.switch_desktop(desktop);
                IpcResponse::ok(req.id, serde_json::to_value(self.desktop_state_info()).unwrap())
            }
            IpcMethod::MoveWindowToDesktop { id, desktop } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.move_window_to_desktop(&win, desktop);
                    IpcResponse::ok(req.id, json!({ "id": id, "desktop": desktop.clamp(1, 9) }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::ToggleWindowSticky { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.toggle_window_sticky(&win);
                    IpcResponse::ok(req.id, json!({ "id": id, "sticky": self.window_is_sticky(&win) }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::GetKeyboardLayout => {
                let info = self.keyboard_layout_info();
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SwitchKeyboardLayout => {
                let info = self.switch_keyboard_layout();
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::GetNightLight => {
                IpcResponse::ok(req.id, serde_json::to_value(self.night_light_info()).unwrap())
            }
            IpcMethod::SetNightLight { enabled, temp_k } => {
                let info = self.set_night_light(enabled, temp_k);
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SetVrr { mode } => {
                let info = self.set_vrr_mode(mode);
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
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
                        let _ = self.display_handle.flush_clients();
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
            IpcMethod::GetLocale => {
                let info = LocaleStateInfo {
                    configured: vexel_i18n::configured_locale(),
                    active: vexel_i18n::current_locale(),
                };
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SetLocale { locale } => {
                let trimmed = locale.trim();
                self.config.locale = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                let active = vexel_i18n::set_locale(trimmed);
                info!(configured = %vexel_i18n::configured_locale(), active = %active, "switched active locale via IPC");
                self.notify_shell(&format!("locale_changed {}", vexel_i18n::configured_locale()));
                let info = LocaleStateInfo {
                    configured: vexel_i18n::configured_locale(),
                    active,
                };
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SetScale { scale } => {
                if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                    return IpcResponse::err(req.id, -32602, "scale must be between 0.5 and 3.0");
                }
                self.apply_output_scale(scale);
                let primary_geo = self.output_geometry_or_default(self.primary_output().as_ref());
                info!(scale, "updated fractional output & UI scale via IPC");
                IpcResponse::ok(
                    req.id,
                    json!({
                        "ui_scale": scale,
                        "logical_width": primary_geo.size.w,
                        "logical_height": primary_geo.size.h,
                    }),
                )
            }
            IpcMethod::SetOutputScale { name, scale } => {
                if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                    return IpcResponse::err(req.id, -32602, "scale must be between 0.5 and 3.0");
                }
                if self.apply_single_output_scale(&name, scale) {
                    info!(output = %name, scale, "updated per-output scale via IPC");
                    IpcResponse::ok(req.id, json!({ "output": name, "scale": scale }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("output '{name}' not found"))
                }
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
            IpcMethod::CaptureScreen { path } => {
                self.pending_screenshot = Some(PathBuf::from(&path));
                self.mark_dirty();
                IpcResponse::ok(req.id, json!({ "queued": path }))
            }
            IpcMethod::SetClipboard { text, png_path } => {
                use smithay::wayland::selection::data_device::set_data_device_selection;
                use crate::handlers::ServerClipboardData;

                if let Some(txt) = text {
                    let bytes = txt.into_bytes();
                    set_data_device_selection(
                        &self.display_handle,
                        &self.seat,
                        vec![
                            "text/plain;charset=utf-8".to_string(),
                            "UTF8_STRING".to_string(),
                            "text/plain".to_string(),
                        ],
                        ServerClipboardData { bytes },
                    );
                    IpcResponse::ok(req.id, json!({ "ok": true }))
                } else if let Some(path) = png_path {
                    match std::fs::read(&path) {
                        Ok(bytes) => {
                            set_data_device_selection(
                                &self.display_handle,
                                &self.seat,
                                vec!["image/png".to_string()],
                                ServerClipboardData { bytes },
                            );
                            IpcResponse::ok(req.id, json!({ "ok": true }))
                        }
                        Err(e) => IpcResponse::err(req.id, -32000, format!("read png failed: {e}")),
                    }
                } else {
                    IpcResponse::err(req.id, -32602, "missing text or png_path")
                }
            }
            IpcMethod::RestartShell { bin } => match self.restart_shell(bin.as_deref()) {
                Ok(path) => IpcResponse::ok(req.id, json!({ "restarted": true, "bin": path })),
                Err(msg) => IpcResponse::err(req.id, -32000, msg),
            },
            IpcMethod::SetDevBinDir { dir } => match dir {
                Some(ref raw) if !raw.trim().is_empty() => {
                    let p = PathBuf::from(raw.trim());
                    if !p.is_dir() {
                        return IpcResponse::err(
                            req.id,
                            -32602,
                            format!("directory does not exist: {}", p.display()),
                        );
                    }
                    self.dev_bin_dir = Some(p.clone());
                    info!(dir = %p.display(), "updated VEXEL dev binary override directory");
                    IpcResponse::ok(req.id, json!({ "dev_bin_dir": p.display().to_string() }))
                }
                _ => {
                    self.dev_bin_dir = None;
                    info!("cleared VEXEL dev binary override directory");
                    IpcResponse::ok(req.id, json!({ "dev_bin_dir": null }))
                }
            },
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
                desktop: self.active_desktop,
                sticky: false,
                rules_applied: false,
                pending_location: None,
                last_acked_serial: None,
            },
        );

        let target_out = self.active_output();
        let area = self.usable_work_area_for(target_out.as_ref());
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
        self.trigger_window_anim(&window, 0.0, 14.0);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        self.focus_window(&window, serial);
    }

    pub fn apply_window_rules_if_needed(&mut self, window: &Window) {
        let Some(key) = Self::window_key(window) else {
            return;
        };
        if self
            .window_meta
            .get(&key)
            .map(|m| m.rules_applied)
            .unwrap_or(true)
        {
            return;
        }
        let (title, app_id) = Self::window_title_and_app_id(window);
        if app_id.is_empty() && title.is_empty() {
            return;
        }
        if let Some(meta) = self.window_meta.get_mut(&key) {
            meta.rules_applied = true;
        }
        let matching: Vec<vexel_protocol::WindowRule> = self
            .config
            .window_rules
            .iter()
            .filter(|r| r.matches(&app_id, &title))
            .cloned()
            .collect();
        if matching.is_empty() {
            return;
        }

        let target_out = self.output_for_window(window).or_else(|| self.active_output());
        let area = self.usable_work_area_for(target_out.as_ref());

        for rule in matching {
            if let Some(ssd) = rule.ssd {
                if let Some(meta) = self.window_meta.get_mut(&key) {
                    meta.ssd = ssd;
                }
            }
            if let Some(d) = rule.desktop {
                let target_d = d.clamp(1, 9);
                if target_d > self.desktop_count {
                    self.desktop_count = target_d;
                }
                if let Some(meta) = self.window_meta.get_mut(&key) {
                    meta.desktop = target_d;
                }
            }
            if let Some(sticky) = rule.sticky {
                if let Some(meta) = self.window_meta.get_mut(&key) {
                    meta.sticky = sticky;
                }
            }
            if rule.width.is_some() || rule.height.is_some() {
                let geo = window.geometry().size;
                let w = rule.width.unwrap_or(geo.w.max(640)).clamp(160, area.size.w.max(320));
                let h = rule.height.unwrap_or(geo.h.max(420)).clamp(120, area.size.h.max(240));
                if let Some(toplevel) = window.toplevel() {
                    toplevel.with_pending_state(|s| {
                        s.size = Some(Size::from((w, h)));
                    });
                    toplevel.send_pending_configure();
                }
            }
            if rule.center == Some(true) {
                let geo = window.geometry().size;
                let w = rule.width.unwrap_or(geo.w.max(640));
                let h = rule.height.unwrap_or(geo.h.max(420));
                let tb_h = if self.window_has_ssd(window) {
                    self.theme.geometry.titlebar_height.max(26) as i32
                } else {
                    0
                };
                let cx = area.loc.x + ((area.size.w - w) / 2).max(0);
                let cy = area.loc.y + tb_h + ((area.size.h - h - tb_h) / 2).max(0);
                self.space.map_element(window.clone(), Point::from((cx, cy)), true);
            }
            if let Some(zone) = rule.snap {
                if rule.floating != Some(true) {
                    self.snap_window_on_output(window, target_out.as_ref(), zone);
                }
            }
        }
        self.notify_shell("windows_changed");
    }

    pub fn handle_xdg_commit(&mut self, surface: &WlSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t.wl_surface() == surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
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

            self.apply_window_rules_if_needed(&window);

            with_states(surface, |states| {
                let _guard = states.cached_state.get::<SurfaceCachedState>();
            });

            // Atomically apply deferred snap/maximize move on the exact commit matching configure!
            let key = surface.id().protocol_id();
            let apply_loc = self.window_meta.get_mut(&key).and_then(|meta| {
                let (want_serial, loc, queued_at) = meta.pending_location?;
                let acked = meta
                    .last_acked_serial
                    .map(|s| s >= want_serial)
                    .unwrap_or(false);
                if acked || queued_at.elapsed() >= Duration::from_millis(200) {
                    meta.pending_location = None;
                    Some(loc)
                } else {
                    None
                }
            });
            if let Some(new_loc) = apply_loc {
                self.space.map_element(window, new_loc, true);
            }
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

/// Approximates normalized RGB channel multipliers (`[0.0..=1.0]`) for a color temperature
/// in Kelvin (2500K warm amber -> 6500K neutral daylight `[1.0, 1.0, 1.0]`).
pub fn kelvin_to_rgb_gains(temp_k: u32) -> [f32; 3] {
    let k = temp_k.clamp(2500, 6500);
    if k >= 6500 {
        return [1.0, 1.0, 1.0];
    }
    let t = (k as f32) / 100.0;
    let r = 1.0_f32;
    let g = ((99.470_8 * t.ln() - 161.119_57) / 255.0).clamp(0.45, 1.0);
    let b = ((138.517_73 * (t - 10.0).max(1.0).ln() - 305.044_8) / 255.0).clamp(0.20, 1.0);
    [r, g, b]
}

/// Builds 16-bit R/G/B DRM CRTC Gamma LUT ramps of length `size` (typically 256 or 1024).
pub fn build_gamma_lut(size: usize, enabled: bool, temp_k: u32) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    let n = size.max(2);
    let gains = if enabled {
        kelvin_to_rgb_gains(temp_k)
    } else {
        [1.0, 1.0, 1.0]
    };
    let denom = (n - 1) as f32;
    let mut r = Vec::with_capacity(n);
    let mut g = Vec::with_capacity(n);
    let mut b = Vec::with_capacity(n);
    for i in 0..n {
        let base = (i as f32 / denom) * 65535.0;
        r.push((base * gains[0]).round().clamp(0.0, 65535.0) as u16);
        g.push((base * gains[1]).round().clamp(0.0, 65535.0) as u16);
        b.push((base * gains[2]).round().clamp(0.0, 65535.0) as u16);
    }
    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::renderer::element::{solid::SolidColorRenderElement, Element, Kind};
    use smithay::output::{Mode as OutputMode, PhysicalProperties, Subpixel};
    use smithay::reexports::calloop::EventLoop;
    use smithay::utils::{Scale, Transform};

    fn make_test_state() -> (EventLoop<'static, VexelState>, Display<VexelState>, VexelState) {
        let event_loop: EventLoop<'static, VexelState> = EventLoop::try_new().unwrap();
        let mut display: Display<VexelState> = Display::new().unwrap();
        let themes_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../themes");
        let theme = Theme::from_file(themes_dir.join("slate-carbon.toml")).unwrap();
        let config = VexelConfig::default();

        let mut state = VexelState::new(
            &mut display,
            event_loop.handle(),
            event_loop.get_signal(),
            None,
            config,
            themes_dir,
            theme,
            "wayland-vexel-test".into(),
            false,
            false,
        );

        let output = Output::new(
            "TEST-1".into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "VEXEL".into(),
                model: "Test".into(),
            },
        );
        let mode = OutputMode {
            size: (2560, 1440).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(smithay::output::Scale::Fractional(1.0)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.outputs.push(output);
        state.relayout_outputs();
        (event_loop, display, state)
    }

    #[test]
    fn chrome_solid_buffers_preserve_ids_and_commit_counter_for_partial_damage() {
        let mut chrome = WindowChromeBuffers::default();
        let scale = Scale::from(1.0);
        let size = Size::from((800, 2));
        let col = [0.3f32, 0.55, 0.96, 1.0];

        chrome.borders[0].update(size, col);
        let e1 = SolidColorRenderElement::from_buffer(&chrome.borders[0], (10, 20), scale, col[3], Kind::Unspecified);

        // Unchanged second frame MUST keep exact same Id and CommitCounter (zero damage!)
        chrome.borders[0].update(size, col);
        let e2 = SolidColorRenderElement::from_buffer(&chrome.borders[0], (10, 20), scale, col[3], Kind::Unspecified);
        assert_eq!(e1.id(), e2.id());
        assert_eq!(e1.current_commit(), e2.current_commit());

        // Changing size MUST keep the same Id but increment CommitCounter
        chrome.borders[0].update((900, 2), col);
        let e3 = SolidColorRenderElement::from_buffer(&chrome.borders[0], (10, 20), scale, col[3], Kind::Unspecified);
        assert_eq!(e1.id(), e3.id());
        assert_ne!(e1.current_commit(), e3.current_commit());
    }

    #[test]
    fn virtual_desktops_snap_ratios_and_ipc_work_end_to_end() {
        let (_ev, _disp, mut state) = make_test_state();
        let out = state.primary_output().unwrap();

        // Virtual desktop IPC & wraparound
        assert_eq!(state.desktop_state_info().active, 1);
        let resp = state.handle_ipc_request(IpcRequest::new(1, IpcMethod::SwitchDesktop { desktop: 3 }));
        assert!(resp.error.is_none());
        assert_eq!(state.active_desktop, 3);
        state.switch_desktop_delta(2); // 3 -> 1 on 4 desktops
        assert_eq!(state.active_desktop, 1);
        state.switch_desktop_delta(-1); // 1 -> 4
        assert_eq!(state.active_desktop, 4);

        // Snap-group split ratio clamping & geometry calculation
        let left_default = state.snap_zone_outer_rect_for(Some(&out), SnapZone::Left);
        let right_default = state.snap_zone_outer_rect_for(Some(&out), SnapZone::Right);
        assert_eq!(left_default.size.w, 1280);
        assert_eq!(right_default.size.w, 1280);
        assert_eq!(left_default.loc.x + left_default.size.w, right_default.loc.x);

        state.set_snap_split_ratio("TEST-1", 0.35);
        let left_35 = state.snap_zone_outer_rect_for(Some(&out), SnapZone::Left);
        let right_35 = state.snap_zone_outer_rect_for(Some(&out), SnapZone::Right);
        assert_eq!(left_35.size.w + right_35.size.w, 2560);
        assert!((left_35.size.w - 896).abs() <= 1);

        // Out-of-bounds ratio gets clamped to 0.25..=0.75
        state.set_snap_split_ratio("TEST-1", 0.05);
        assert!((state.snap_split_ratio_for(Some(&out)) - 0.25).abs() < 1e-4);

        // IPC Ping & invalid scale rejection
        let ping = state.handle_ipc_request(IpcRequest::new(2, IpcMethod::Ping));
        assert!(ping.error.is_none());
        let bad_scale = state.handle_ipc_request(IpcRequest::new(3, IpcMethod::SetScale { scale: 9.0 }));
        assert!(bad_scale.error.is_some());
    }

    #[test]
    fn parses_hex_colors_cleanly() {
        let c = parse_hex_rgba("#4c8bf5").unwrap();
        assert!((c[0] - 76.0 / 255.0).abs() < 1e-4);
        assert!((c[1] - 139.0 / 255.0).abs() < 1e-4);
        assert!((c[2] - 245.0 / 255.0).abs() < 1e-4);
        assert!((c[3] - 1.0).abs() < 1e-4);
        assert!(parse_hex_rgba("bad").is_none());
    }

    #[test]
    fn night_light_gamma_lut_and_vrr_ipc_work() {
        // 6500K / disabled -> strict identity ramp
        let (r0, g0, b0) = build_gamma_lut(256, false, 3400);
        assert_eq!(r0[0], 0);
        assert_eq!(r0[255], 65535);
        assert_eq!(r0, g0);
        assert_eq!(g0, b0);

        // 3400K enabled -> warm tint (R > G > B)
        let (rw, gw, bw) = build_gamma_lut(256, true, 3400);
        assert_eq!(rw[255], 65535);
        assert!(gw[255] < rw[255]);
        assert!(bw[255] < gw[255]);
        assert!(bw[255] > 15000);

        let (_ev, _disp, mut state) = make_test_state();
        let resp = state.handle_ipc_request(IpcRequest::new(
            10,
            IpcMethod::SetNightLight {
                enabled: true,
                temp_k: Some(3800),
            },
        ));
        assert!(resp.error.is_none());
        assert!(state.night_light_enabled);
        assert_eq!(state.night_light_temp_k, 3800);
        assert!(state.night_light_dirty);

        let vrr_resp = state.handle_ipc_request(IpcRequest::new(
            11,
            IpcMethod::SetVrr {
                mode: VrrMode::Always,
            },
        ));
        assert!(vrr_resp.error.is_none());
        assert!(state.desired_vrr_enabled());
    }

    #[test]
    fn default_xkb_keymap_matches_mint_altgr_intl_and_caps_escape() {
        use smithay::backend::input::KeyState;
        use smithay::input::keyboard::{keysyms, FilterResult, Keycode};
        use smithay::utils::SERIAL_COUNTER;

        let (_ev, _disp, mut state) = make_test_state();
        let info = state.keyboard_layout_info();
        assert_eq!(info.layouts, vec!["us".to_string()]);
        assert_eq!(info.active_short, "US");

        let kb = state.seat.get_keyboard().expect("keyboard initialized");
        let layout_name = kb.with_xkb_state(&mut state, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            xkb.layout_name(xkb.active_layout()).to_string()
        });
        assert!(
            layout_name.contains("AltGr"),
            "expected us(altgr-intl) layout name, got: {layout_name}"
        );

        // Caps Lock (evdev 58 -> XKB 66) must map to Escape via caps:escape
        let caps_sym = kb.input(
            &mut state,
            Keycode::new(58 + 8),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            1,
            |_, _, handle| FilterResult::Intercept(handle.modified_sym().raw()),
        );
        assert_eq!(caps_sym, Some(keysyms::KEY_Escape));
        let _ = kb.input(
            &mut state,
            Keycode::new(58 + 8),
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            2,
            |_, _, _| FilterResult::Intercept(()),
        );

        // Right Alt / AltGr (evdev 100 -> XKB 108) + Q (evdev 16 -> XKB 24) must produce 'ä'
        let _ = kb.input(
            &mut state,
            Keycode::new(100 + 8),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            3,
            |_, _, _| FilterResult::Intercept(()),
        );
        let ae_sym = kb.input(
            &mut state,
            Keycode::new(16 + 8),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            4,
            |_, _, handle| FilterResult::Intercept(handle.modified_sym().raw()),
        );
        assert_eq!(ae_sym, Some(keysyms::KEY_adiaeresis));
        let _ = kb.input(
            &mut state,
            Keycode::new(16 + 8),
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            5,
            |_, _, _| FilterResult::Intercept(()),
        );
        let _ = kb.input(
            &mut state,
            Keycode::new(100 + 8),
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            6,
            |_, _, _| FilterResult::Intercept(()),
        );

        // Super (evdev 125 -> XKB 133) + Space (evdev 57 -> XKB 65) must still produce Space (launcher!)
        let _ = kb.input(
            &mut state,
            Keycode::new(125 + 8),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            7,
            |_, _, _| FilterResult::Intercept(()),
        );
        let space_sym = kb.input(
            &mut state,
            Keycode::new(57 + 8),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            8,
            |_, mods, handle| FilterResult::Intercept((mods.logo, handle.modified_sym().raw())),
        );
        assert_eq!(space_sym, Some((true, keysyms::KEY_space)));
    }
}
