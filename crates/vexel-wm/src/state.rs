use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use smithay::{
    backend::{
        allocator::Format as DrmFormat,
        renderer::{
            element::{memory::MemoryRenderBuffer, solid::SolidColorBuffer, texture::TextureBuffer},
            gles::GlesTexture,
        },
    },
    desktop::{layer_map_for_output, PopupKind, PopupManager, Space, Window, WindowSurfaceType},
    input::{
        keyboard::XkbConfig,
        pointer::{CursorIcon, CursorImageStatus},
        Seat, SeatState,
    },
    output::Output,
    reexports::{
        calloop::{channel as calloop_channel, LoopHandle, LoopSignal},
        input::{AccelProfile, ClickMethod, Device as LibinputDevice, ScrollMethod},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason, ObjectId},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{
            with_states, with_surface_tree_downward, CompositorClientState, CompositorState,
            TraversalAction,
        },
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufState},
        fractional_scale::{with_fractional_scale, FractionalScaleManagerState},
        idle_inhibit::IdleInhibitManagerState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            data_device::DataDeviceState,
            primary_selection::PrimarySelectionState,
            wlr_data_control::DataControlState,
        },
        session_lock::{LockSurface, SessionLockManagerState},
        shell::{
            wlr_layer::{ExclusiveZone, Layer, WlrLayerShellState},
            xdg::{
                decoration::XdgDecorationState, SurfaceCachedState, ToplevelSurface, XdgShellState,
                XdgToplevelSurfaceData,
            },
        },
        shm::ShmState,
        viewporter::ViewporterState,
    },
};
use tracing::{error, info, warn};
use vexel_protocol::{
    ColorSchemePreference, DebugSnapshot, DesktopStateInfo, IpcMethod, IpcRequest, IpcResponse,
    KeyboardLayoutInfo, LayerSurfaceInfo, LocaleStateInfo, NightLightInfo, PointerConfig, SnapZone,
    SystemStats, Theme, VexelConfig, VrrMode, WindowInfo,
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
    pub initial_clamped: bool,
    pub pending_center: bool,
    pub fullscreen_saved_ssd: Option<bool>,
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
    pub desktop: u8,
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
    pub maximized: bool,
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

/// Globally unique Wayland surface identifier across all clients (`ObjectId` includes client identity).
pub type WindowKey = ObjectId;

#[derive(Debug, Clone, Copy)]
pub struct WindowAnim {
    pub start: Instant,
    pub duration_ms: u32,
    pub from_dx: f32,
    pub from_dy: f32,
}

pub struct TitlebarTextCache {
    pub key: TitleCacheKey,
    pub buffer: TextureBuffer<GlesTexture>,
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

/// Result of a background wallpaper decode (scaled to cover the output, plus optional blur).
pub struct DecodedWallpaper {
    pub canvas: vexel_ui::Canvas,
    pub blurred: Option<vexel_ui::Canvas>,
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
    pub supported_dmabuf_formats: HashSet<DrmFormat>,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    #[allow(dead_code)]
    pub cursor_shape_manager_state: CursorShapeManagerState,
    pub session_lock_state: SessionLockManagerState,
    #[allow(dead_code)]
    pub idle_inhibit_state: IdleInhibitManagerState,
    pub seat_state: SeatState<VexelState>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    #[allow(dead_code)]
    pub relative_pointer_state: RelativePointerManagerState,
    #[allow(dead_code)]
    pub pointer_constraints_state: PointerConstraintsState,
    #[allow(dead_code)]
    pub presentation_state: PresentationState,
    pub popups: PopupManager,

    pub seat: Seat<VexelState>,
    pub pointer_location: Point<f64, Logical>,
    pub cursor_status: CursorImageStatus,
    pub wm_cursor_override: Option<CursorIcon>,
    pub modifiers_logo: bool,
    pub modifiers_alt: bool,
    /// Accumulated 3-finger touchpad swipe gesture `(fingers, dx, dy)` for virtual desktop switching.
    pub swipe_gesture: Option<(u32, f64, f64)>,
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
    /// Bare-metal DPMS screen blanking & laptop lid clamshell state
    pub dpms_off: bool,
    pub dpms_dirty: bool,
    pub lid_closed: bool,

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
    pub window_anims: HashMap<WindowKey, WindowAnim>,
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
    /// Optional `--greeter <CMD>` kiosk mode command (used by `greetd` for `vexel-greeter`).
    pub greeter_cmd: Option<String>,
    /// PID of the spawned greeter child process (terminated on Drop if still alive).
    pub greeter_pid: Option<u32>,
    /// Set by `request_exit()` to terminate the backend main loop cleanly.
    pub should_exit: bool,

    pub text_engine: TextEngine,
    pub title_cache: HashMap<WindowKey, TitlebarTextCache>,
    pub chrome_cache: HashMap<WindowKey, WindowChromeBuffers>,
    pub alt_tab_cache: Option<AltTabCache>,
    pub snap_preview_buffers: SnapPreviewBuffers,
    pub seam_buffers: Vec<SolidColorBuffer>,
    pub wallpaper_cache: HashMap<WallpaperCacheKey, TextureBuffer<GlesTexture>>,
    pub blurred_wallpaper_cache: HashMap<WallpaperCacheKey, vexel_ui::Canvas>,
    /// Custom wallpapers currently being decoded off the render thread.
    pub wallpaper_decode_pending: std::collections::HashSet<WallpaperCacheKey>,
    /// Finished decodes waiting for GPU upload: `None` = decode failed (use theme wallpaper).
    pub wallpaper_decoded: HashMap<WallpaperCacheKey, Option<DecodedWallpaper>>,

    /// Active Aero-Snap preview target `(output_name, zone)`.
    pub snap_preview: Option<(String, SnapZone)>,
    pub last_titlebar_click: Option<(WindowKey, Instant, Point<f64, Logical>)>,
    /// Tracks a held left-click on a titlebar button so Close/Max/Min trigger on Release (cancellable!).
    pub pressed_titlebar_btn: Option<(WindowKey, TitlebarBtn)>,
    /// Single source of truth for the topmost hovered titlebar button (prevents occluded button highlights).
    pub hovered_titlebar_btn: Option<(WindowKey, TitlebarBtn)>,
    /// Most-Recently-Used window IDs (index 0 = most recently focused) for Windows-style Alt+Tab.
    pub window_mru: Vec<u64>,
    /// Active Alt+Tab / Super+Tab window switcher overlay state.
    pub alt_tab: Option<AltTabState>,
    /// Live offscreen RGBA thumbnails (`None` = attempted but empty/failed) captured when Alt+Tab opens.
    pub alt_tab_thumbs: HashMap<u64, Option<(u32, u32, Vec<u8>)>>,
    /// Tracked child processes spawned by the compositor so exited apps are reaped cleanly (no zombies).
    pub spawned_children: std::cell::RefCell<Vec<std::process::Child>>,
    /// Pending `zwlr-screencopy-v1` frame requests fulfilled on the next render pass.
    pub pending_screencopies: Vec<PendingScreencopy>,

    pub next_window_id: u64,
    pub cascade_step: i32,
    pub window_meta: HashMap<WindowKey, WindowMeta>,
    /// Incremented whenever input, Wayland commits, or WM state mutates visual output.
    pub damage_generation: u64,
    /// Per-output damage generation so pointer/client updates on one monitor don't force static
    /// sibling monitors to re-render and page-flip unnecessarily.
    pub output_damage_gen: HashMap<String, u64>,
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
    /// Handle to auto-spawned `xwayland-satellite` so WM exit/restart leaves zero duplicate daemons.
    pub xwayland_child: Option<Child>,
    /// Handle to auto-spawned `vexel-polkit` so WM exit/restart leaves zero duplicate daemons.
    pub polkit_child: Option<Child>,
    /// Optional dev binary directory (from `VEXEL_BIN_DIR` or `vexel-ctl dev-bin`) checked first for `vexel-*` apps.
    pub dev_bin_dir: Option<PathBuf>,
    /// Background-sampled PSS (KiB) so `GetStats` never stalls the compositor thread on `/proc/self/smaps_rollup`.
    pub wm_pss_kib: Arc<AtomicU64>,
    /// Non-blocking channel to deliver control notifications to `vexel-shell` off the main thread.
    pub shell_notify_tx: SyncSender<String>,
    /// Serialized background worker channel for GTK/Qt/Portal theme sync (coalesces rapid switches).
    pub theme_sync_tx: SyncSender<(Theme, ColorSchemePreference, Option<String>, bool)>,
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
        greeter_cmd: Option<String>,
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
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let data_control_state = DataControlState::new::<Self, _>(&dh, Some(&primary_selection_state), |_| true);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&dh);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, libc::CLOCK_MONOTONIC as u32);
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

        // PSS is sampled lazily when a client asks for stats (see `current_pss_kib`) instead
        // of by a thread that woke every 3 s and walked all VMAs under mmap_lock forever.
        let wm_pss_kib = Arc::new(AtomicU64::new(read_self_pss_kib()));

        let (shell_notify_tx, shell_notify_rx) = mpsc::sync_channel::<String>(32);
        let _ = std::thread::Builder::new()
            .name("vexel-shell-notify".into())
            .spawn(move || {
                while let Ok(first) = shell_notify_rx.recv() {
                    let mut batch = vec![first];
                    while let Ok(next) = shell_notify_rx.try_recv() {
                        if batch.last().map(|s| s.as_str()) != Some(next.as_str()) {
                            batch.push(next);
                        }
                    }
                    let sock = vexel_protocol::ipc::default_shell_socket_path();
                    if let Ok(mut stream) = UnixStream::connect(&sock) {
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                        for cmd in batch {
                            if writeln!(stream, "{cmd}").is_err() {
                                break;
                            }
                        }
                        let _ = stream.flush();
                    }
                }
            });

        let (theme_sync_tx, theme_sync_rx) =
            mpsc::sync_channel::<(Theme, ColorSchemePreference, Option<String>, bool)>(4);
        let _ = std::thread::Builder::new()
            .name("vexel-theme-sync".into())
            .spawn(move || {
                while let Ok(mut latest) = theme_sync_rx.recv() {
                    // Coalesce rapid theme switches so theme-sync files are never written concurrently
                    while let Ok(next) = theme_sync_rx.try_recv() {
                        latest = next;
                    }
                    let (theme, scheme, cursor_override, apply_host) = latest;
                    match vexel_protocol::sync_theme_with_options(
                        &theme,
                        scheme,
                        cursor_override.as_deref(),
                        apply_host,
                    ) {
                        Ok(report) => {
                            if apply_host && !report.portal_synced {
                                warn!(
                                    theme = %report.theme_id,
                                    scheme = scheme.as_str(),
                                    "theme synced files, but gsettings/dconf portal color-scheme update failed"
                                );
                            }
                            info!(
                                theme = %report.theme_id,
                                scheme = scheme.as_str(),
                                host_applied = report.host_applied,
                                portal_synced = report.portal_synced,
                                files = report.written_files.len(),
                                "synced VEXEL theme tokens"
                            );
                        }
                        Err(err) => warn!(error = %err, "theme sync failed"),
                    }
                }
            });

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
            supported_dmabuf_formats: HashSet::new(),
            output_manager_state,
            cursor_shape_manager_state,
            session_lock_state,
            idle_inhibit_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            data_control_state,
            relative_pointer_state,
            pointer_constraints_state,
            presentation_state,
            popups: PopupManager::default(),
            seat,
            pointer_location: Point::from((0.0, 0.0)),
            cursor_status: CursorImageStatus::default_named(),
            wm_cursor_override: None,
            modifiers_logo: false,
            modifiers_alt: false,
            swipe_gesture: None,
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
            dpms_off: false,
            dpms_dirty: false,
            lid_closed: false,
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
            greeter_cmd,
            greeter_pid: None,
            should_exit: false,
            text_engine: TextEngine::new(),
            title_cache: HashMap::new(),
            chrome_cache: HashMap::new(),
            alt_tab_cache: None,
            snap_preview_buffers: SnapPreviewBuffers::default(),
            seam_buffers: Vec::new(),
            wallpaper_cache: HashMap::new(),
            blurred_wallpaper_cache: HashMap::new(),
            wallpaper_decode_pending: std::collections::HashSet::new(),
            wallpaper_decoded: HashMap::new(),
            snap_preview: None,
            last_titlebar_click: None,
            pressed_titlebar_btn: None,
            hovered_titlebar_btn: None,
            window_mru: Vec::new(),
            alt_tab: None,
            alt_tab_thumbs: HashMap::new(),
            spawned_children: std::cell::RefCell::new(Vec::new()),
            pending_screencopies: Vec::new(),
            next_window_id: 1,
            cascade_step: 0,
            window_meta: HashMap::new(),
            damage_generation: 1,
            output_damage_gen: HashMap::new(),
            last_user_activity: Instant::now(),
            pending_screenshot: None,
            pending_vt_switch: None,
            xwayland_display: None,
            shell_child: None,
            xwayland_child: None,
            polkit_child: None,
            dev_bin_dir: std::env::var_os("VEXEL_BIN_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_dir()),
            wm_pss_kib,
            shell_notify_tx,
            theme_sync_tx,
        }
    }

    pub fn is_greeter_mode(&self) -> bool {
        self.greeter_cmd.is_some()
    }

    pub fn request_exit(&mut self) {
        self.should_exit = true;
        self.loop_signal.stop();
    }

    pub fn mark_dirty(&mut self) {
        self.damage_generation = self.damage_generation.wrapping_add(1);
        // Hot path (every key/pointer event): no per-output String clones. Outputs without an
        // entry fall back to the global `damage_generation` (see `output_damage_generation`),
        // which was just bumped, so they are dirty as well.
        for gen in self.output_damage_gen.values_mut() {
            *gen = gen.wrapping_add(1);
        }
        // Rare path (new output): create its entry once so later per-output marks on other
        // outputs no longer make it look dirty through the global fallback.
        if self.output_damage_gen.len() < self.outputs.len() {
            for out in &self.outputs {
                self.output_damage_gen.entry(out.name()).or_insert(self.damage_generation);
            }
        }
    }

    pub fn mark_output_dirty(&mut self, output_name: &str) {
        self.damage_generation = self.damage_generation.wrapping_add(1);
        if let Some(entry) = self.output_damage_gen.get_mut(output_name) {
            *entry = entry.wrapping_add(1);
        } else {
            self.output_damage_gen.insert(output_name.to_string(), 1);
        }
    }

    pub fn track_child(&self, child: std::process::Child) {
        if let Ok(mut list) = self.spawned_children.try_borrow_mut() {
            list.push(child);
        }
    }

    pub fn reap_children(&self) {
        if let Ok(mut list) = self.spawned_children.try_borrow_mut() {
            list.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        }
    }

    pub fn output_damage_generation(&self, output_name: &str) -> u64 {
        self.output_damage_gen
            .get(output_name)
            .copied()
            .unwrap_or(self.damage_generation)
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

    /// Re-lays out all outputs in global Space coordinates, honoring per-output
    /// `primary`, `x`/`y` coordinates, and `transform` from `vexel.kdl`.
    pub fn relayout_outputs(&mut self) {
        if let Some(primary_idx) = self.outputs.iter().position(|o| {
            self.config
                .outputs
                .get(&o.name())
                .map(|c| c.primary)
                .unwrap_or(false)
        }) {
            if primary_idx > 0 {
                let primary = self.outputs.remove(primary_idx);
                self.outputs.insert(0, primary);
            }
        }

        let mut cursor_x = 0;
        let outputs = self.outputs.clone();
        for out in outputs {
            let ocfg = self.config.outputs.get(&out.name()).cloned();
            if let Some(ref cfg) = ocfg {
                let tr = match cfg.transform {
                    vexel_protocol::OutputTransform::Normal => smithay::utils::Transform::Normal,
                    vexel_protocol::OutputTransform::Rotate90 => smithay::utils::Transform::_90,
                    vexel_protocol::OutputTransform::Rotate180 => smithay::utils::Transform::_180,
                    vexel_protocol::OutputTransform::Rotate270 => smithay::utils::Transform::_270,
                };
                if out.current_transform() != tr {
                    out.change_current_state(None, Some(tr), None, None);
                }
            }
            let pos = match ocfg.and_then(|c| c.x.zip(c.y)) {
                Some((cx, cy)) => (cx, cy),
                None => (cursor_x, 0),
            };
            self.space.map_output(&out, pos);
            let geo = self.output_geometry_or_default(Some(&out));
            cursor_x = cursor_x.max(pos.0 + geo.size.w);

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
        self.wallpaper_cache.clear();
        self.blurred_wallpaper_cache.clear();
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
                Self::set_surface_tree_preferred_scale(layer.wl_surface(), scale_f64);
                layer.layer_surface().send_pending_configure();
            }
        }
        self.relayout_outputs();
        self.clamp_windows_to_outputs();
        self.pointer_location =
            self.clamp_pointer_to_outputs(self.pointer_location, self.pointer_location);

        for window in self.space.elements() {
            Self::set_window_preferred_scale(window, scale_f64);
        }
        self.notify_shell("theme_changed");
        self.mark_dirty();
    }

    pub fn apply_single_output_scale(&mut self, name: &str, scale: f32) -> bool {
        let clamped = scale.clamp(0.5, 3.0);
        let Some(output) = self.outputs.iter().find(|o| o.name() == name).cloned() else {
            return false;
        };
        self.config.output_scales.insert(name.to_string(), clamped);
        if self.outputs.len() == 1 || self.primary_output().as_ref() == Some(&output) {
            self.theme.typography.ui_scale = clamped;
        }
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
            Self::set_surface_tree_preferred_scale(layer.wl_surface(), scale_f64);
            layer.layer_surface().send_pending_configure();
        }
        self.relayout_outputs();
        self.title_cache.clear();
        self.wallpaper_cache.clear();
        self.blurred_wallpaper_cache.clear();
        self.alt_tab_cache = None;
        self.clamp_windows_to_outputs();
        self.pointer_location =
            self.clamp_pointer_to_outputs(self.pointer_location, self.pointer_location);
        for window in self.space.elements() {
            if self.output_for_window(window).as_ref().map(|o| o.name()) == Some(name.to_string()) {
                Self::set_window_preferred_scale(window, scale_f64);
            }
        }
        self.notify_shell("theme_changed");
        self.mark_dirty();
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_output_config(
        &mut self,
        name: &str,
        x: Option<i32>,
        y: Option<i32>,
        transform: Option<vexel_protocol::OutputTransform>,
        primary: Option<bool>,
        width: Option<i32>,
        height: Option<i32>,
        refresh_mhz: Option<i32>,
    ) -> bool {
        let Some(output) = self.outputs.iter().find(|o| o.name() == name).cloned() else {
            return false;
        };
        if primary == Some(true) {
            for ocfg in self.config.outputs.values_mut() {
                ocfg.primary = false;
            }
        }
        let entry = self.config.outputs.entry(name.to_string()).or_default();
        if let Some(nx) = x {
            entry.x = Some(nx.clamp(-16384, 16384));
        }
        if let Some(ny) = y {
            entry.y = Some(ny.clamp(-16384, 16384));
        }
        if let Some(tr) = transform {
            entry.transform = tr;
        }
        if let Some(pr) = primary {
            entry.primary = pr;
        }
        if let (Some(w), Some(h)) = (width, height) {
            let hz = refresh_mhz.unwrap_or(60_000);
            let target_mode = output
                .modes()
                .into_iter()
                .find(|m| m.size.w == w && m.size.h == h && (m.refresh - hz).abs() <= 1000)
                .unwrap_or(smithay::output::Mode {
                    size: (w.max(320), h.max(200)).into(),
                    refresh: hz.max(24_000),
                });
            output.change_current_state(Some(target_mode), None, None, None);
            entry.mode = Some(format!("{w}x{h}@{:.0}", hz as f32 / 1000.0));
        }

        self.relayout_outputs();
        self.title_cache.clear();
        self.wallpaper_cache.clear();
        self.blurred_wallpaper_cache.clear();
        self.alt_tab_cache = None;
        self.clamp_windows_to_outputs();
        self.pointer_location =
            self.clamp_pointer_to_outputs(self.pointer_location, self.pointer_location);
        self.notify_shell("theme_changed");
        self.mark_dirty();
        true
    }

    pub fn list_output_infos(&self) -> Vec<vexel_protocol::OutputInfo> {
        let primary_name = self.primary_output().map(|o| o.name());
        self.outputs
            .iter()
            .map(|o| {
                let geo = self.output_geometry_or_default(Some(o));
                let mode = o.current_mode();
                let (w, h, refresh) = mode
                    .map(|m| (m.size.w, m.size.h, m.refresh))
                    .unwrap_or((geo.size.w, geo.size.h, 60_000));
                let transform = match o.current_transform() {
                    smithay::utils::Transform::_90 => vexel_protocol::OutputTransform::Rotate90,
                    smithay::utils::Transform::_180 => vexel_protocol::OutputTransform::Rotate180,
                    smithay::utils::Transform::_270 => vexel_protocol::OutputTransform::Rotate270,
                    _ => vexel_protocol::OutputTransform::Normal,
                };
                let mut available_modes: Vec<vexel_protocol::OutputModeInfo> = Vec::new();
                for m in o.modes() {
                    let info = vexel_protocol::OutputModeInfo {
                        width: m.size.w,
                        height: m.size.h,
                        refresh_mhz: m.refresh,
                    };
                    if !available_modes.iter().any(|e| {
                        e.width == info.width
                            && e.height == info.height
                            && (e.refresh_mhz - info.refresh_mhz).abs() <= 500
                    }) {
                        available_modes.push(info);
                    }
                }
                if available_modes.is_empty() {
                    available_modes.push(vexel_protocol::OutputModeInfo {
                        width: w,
                        height: h,
                        refresh_mhz: refresh,
                    });
                }
                available_modes.sort_by(|a, b| {
                    (b.width * b.height)
                        .cmp(&(a.width * a.height))
                        .then_with(|| b.refresh_mhz.cmp(&a.refresh_mhz))
                });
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
                    transform,
                    primary: primary_name.as_deref() == Some(o.name().as_str()),
                    available_modes,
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

    pub fn surface_key(surface: &WlSurface) -> WindowKey {
        surface.id()
    }

    pub fn window_key(window: &Window) -> Option<WindowKey> {
        window.toplevel().map(|t| t.wl_surface().id())
    }

    pub fn window_has_ssd(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.ssd)
            .unwrap_or(false)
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
        let key = Self::surface_key(surface.wl_surface());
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

    pub fn layer_has_exclusive_keyboard(&self) -> bool {
        let Some(focused) = self.seat.get_keyboard().and_then(|kb| kb.current_focus()) else {
            return false;
        };
        for output in &self.outputs {
            let map = layer_map_for_output(output);
            let is_excl = map
                .layers()
                .find(|l| l.wl_surface() == &focused)
                .map(|layer| {
                    matches!(
                        layer.cached_state().keyboard_interactivity,
                        smithay::wayland::shell::wlr_layer::KeyboardInteractivity::Exclusive
                    )
                })
                .unwrap_or(false);
            if is_excl {
                return true;
            }
        }
        false
    }

    pub fn set_surface_tree_preferred_scale(root: &WlSurface, scale_f64: f64) {
        with_surface_tree_downward(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |_, states, _| {
                with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
            },
            |_, _, _| true,
        );
    }

    pub fn set_window_preferred_scale(window: &Window, scale_f64: f64) {
        if let Some(toplevel) = window.toplevel() {
            let root = toplevel.wl_surface();
            Self::set_surface_tree_preferred_scale(root, scale_f64);
            for (popup, _) in PopupManager::popups_for_surface(root) {
                Self::set_surface_tree_preferred_scale(popup.wl_surface(), scale_f64);
            }
        }
    }

    pub fn sync_window_preferred_scale(&self, window: &Window, output: &Output) {
        let scale_f64 = output.current_scale().fractional_scale();
        Self::set_window_preferred_scale(window, scale_f64);
    }

    /// Clamps pointer motion so it never enters an invisible void between mixed-height monitors.
    /// Zero heap allocations per call (called at up to 1000Hz for gaming mice).
    pub fn clamp_pointer_to_outputs(
        &self,
        old_pos: Point<f64, Logical>,
        new_pos: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        let mut any = false;
        let mut best = new_pos;
        let mut best_dist = f64::INFINITY;
        for o in &self.outputs {
            let Some(r) = self.space.output_geometry(o) else {
                continue;
            };
            any = true;
            if r.to_f64().contains(new_pos) {
                return new_pos;
            }
            let cx = new_pos
                .x
                .clamp(r.loc.x as f64, (r.loc.x + r.size.w - 1).max(r.loc.x) as f64);
            let cy = new_pos
                .y
                .clamp(r.loc.y as f64, (r.loc.y + r.size.h - 1).max(r.loc.y) as f64);
            let dist = (new_pos.x - cx).hypot(new_pos.y - cy);
            if dist < best_dist {
                best_dist = dist;
                best = Point::from((cx, cy));
            }
        }
        if !any {
            new_pos
        } else if best_dist.is_finite() {
            best
        } else {
            old_pos
        }
    }

    /// Returns whether a DRM connector name refers to a built-in laptop display (`eDP-*`, `LVDS-*`, `DSI-*`).
    pub fn is_internal_output(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        lower.starts_with("edp") || lower.starts_with("lvds") || lower.starts_with("dsi")
    }

    /// Returns the logical top-left origin of a toplevel, layer, or popup surface in global space.
    pub fn surface_origin(&self, surface: &WlSurface) -> Option<Point<i32, Logical>> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        for win in self.space.elements() {
            if win.toplevel().map(|t| t.wl_surface() == &root).unwrap_or(false) {
                let loc = self.space.element_location(win)?;
                return Some(loc - win.geometry().loc);
            }
        }
        for out in &self.outputs {
            let out_geo = self.space.output_geometry(out)?;
            let map = layer_map_for_output(out);
            for layer in map.layers() {
                if layer.wl_surface() == &root {
                    let geo = map.layer_geometry(layer)?;
                    return Some(out_geo.loc + geo.loc);
                }
            }
        }
        None
    }

    /// Unconstrains an XDG popup against its parent's output geometry so context menus
    /// and dropdowns near screen edges stay visible instead of clipping off-screen.
    pub fn unconstrain_popup(&self, popup: &smithay::wayland::shell::xdg::PopupSurface) {
        let Some(root) = smithay::desktop::find_popup_root_surface(&PopupKind::Xdg(popup.clone())).ok() else {
            return;
        };
        let Some(root_loc) = self.surface_origin(&root) else {
            return;
        };
        let out_geo = self
            .output_at(root_loc.to_f64())
            .and_then(|o| self.space.output_geometry(&o))
            .unwrap_or_else(|| self.output_geometry_or_default(self.primary_output().as_ref()));
        let mut target = out_geo;
        target.loc -= root_loc;
        target.loc -= smithay::desktop::get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }

    /// Handles laptop lid open/close:
    /// - Single display (undocked): lock screen and power off panel via DPMS.
    /// - Multi-display (docked clamshell): keep session active on external displays,
    ///   DPMS-off internal `eDP-*` panel, and rescue pointer/windows onto external display.
    pub fn handle_lid_switch(&mut self, closed: bool) {
        self.lid_closed = closed;
        self.dpms_dirty = true;
        if closed {
            let external = self
                .outputs
                .iter()
                .find(|o| !Self::is_internal_output(&o.name()))
                .cloned();
            if let Some(ext_out) = external {
                info!(external = %ext_out.name(), "laptop lid closed while docked — entering clamshell mode");
                if let Some(ext_geo) = self.space.output_geometry(&ext_out) {
                    let on_internal = self
                        .output_at(self.pointer_location)
                        .map(|o| Self::is_internal_output(&o.name()))
                        .unwrap_or(false);
                    if on_internal {
                        self.pointer_location = (
                            ext_geo.loc.x as f64 + ext_geo.size.w as f64 * 0.5,
                            ext_geo.loc.y as f64 + ext_geo.size.h as f64 * 0.5,
                        )
                            .into();
                    }
                    // Rescue windows currently sitting on the closed internal panel
                    let stranded: Vec<Window> = self
                        .space
                        .elements()
                        .filter(|w| {
                            self.output_for_window(w)
                                .map(|o| Self::is_internal_output(&o.name()))
                                .unwrap_or(false)
                        })
                        .cloned()
                        .collect();
                    for win in stranded {
                        let wgeo = win.geometry();
                        let nx = ext_geo.loc.x + ((ext_geo.size.w - wgeo.size.w) / 2).max(0);
                        let ny = ext_geo.loc.y + ((ext_geo.size.h - wgeo.size.h) / 2).max(24);
                        self.space.map_element(win, (nx, ny), false);
                    }
                }
            } else {
                info!("laptop lid closed (single display) — locking session and blanking display");
                if !self.is_screen_locked() && !self.is_greeter_mode() {
                    self.spawn_command("vexel-lock");
                }
                self.dpms_off = true;
            }
        } else {
            info!("laptop lid opened — waking display(s)");
            self.dpms_off = false;
            self.last_user_activity = Instant::now();
        }
        self.mark_dirty();
    }

    /// Rescues any windows stranded off-screen after monitor hotplug or resolution change.
    pub fn clamp_windows_to_outputs(&mut self) {
        let Some(primary) = self.primary_output() else {
            return;
        };
        let all_windows: Vec<Window> = self.space.elements().cloned().collect();
        for win in all_windows {
            let target_out = self.output_for_window(&win).unwrap_or_else(|| primary.clone());
            if let Some(zone) = self.window_snap(&win) {
                self.snap_window_on_output(&win, Some(&target_out), zone);
                continue;
            }
            let Some(loc) = self.space.element_location(&win) else {
                continue;
            };
            let area = self.usable_work_area_for(Some(&target_out));
            let tb_h = if self.window_has_ssd(&win) {
                self.theme.geometry.titlebar_height.max(26) as i32
            } else {
                0
            };
            let size = win.geometry().size;
            let w = size.w.max(160);
            let max_x = (area.loc.x + area.size.w - w.min(area.size.w)).max(area.loc.x);
            let min_y = area.loc.y + tb_h;
            let max_y = (area.loc.y + area.size.h - 48).max(min_y);
            let new_loc = Point::from((
                loc.x.clamp(area.loc.x, max_x),
                loc.y.clamp(min_y, max_y),
            ));
            if new_loc != loc {
                self.space.map_element(win.clone(), new_loc, true);
            }
            self.sync_window_preferred_scale(&win, &target_out);
        }
        self.notify_shell("windows_changed");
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
        if self.alt_tab.is_some() {
            return None;
        }
        if let Some(hit) = self.layer_surface_under(pos, &[Layer::Overlay, Layer::Top]) {
            return Some(hit);
        }

        let pt = Point::from((pos.x.round() as i32, pos.y.round() as i32));
        for window in self.space.elements().rev() {
            if !self.window_is_visible(window) {
                continue;
            }
            if let Some(location) = self.space.element_location(window) {
                // `window.render_elements` draws at `location - window.geometry().loc` so CSD
                // shadow margins (`xdg_surface.set_window_geometry`) align with `location`.
                // Pointer hit-testing must apply the exact same `render_location` offset!
                let render_location = location - window.geometry().loc;
                if let Some((s, p)) =
                    window.surface_under(pos - render_location.to_f64(), WindowSurfaceType::ALL)
                {
                    return Some((s, (p + render_location).to_f64()));
                }
                if self.window_has_ssd(window) {
                    let geo = window.geometry();
                    if geo.size.w > 0 && geo.size.h > 0 {
                        let layout =
                            crate::decorations::compute_titlebar_layout(location, geo.size, &self.theme);
                        if layout.outer.contains(pt) {
                            return None;
                        }
                    }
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
        self.notify_shell(&format!("osd desktop {}/{}", self.active_desktop, self.desktop_count));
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

    pub fn move_window_to_desktop_delta(&mut self, window: &Window, delta: i8) {
        let count = self.desktop_count.clamp(1, 9) as i16;
        let cur = self.window_desktop(window) as i16;
        let next = ((cur - 1 + delta as i16).rem_euclid(count) + 1) as u8;
        self.move_window_to_desktop(window, next);
    }

    pub fn move_window_to_monitor(&mut self, window: &Window, delta: i8) {
        if self.outputs.len() <= 1 {
            return;
        }
        let cur_out = self.output_for_window(window);
        let cur_idx = cur_out
            .as_ref()
            .and_then(|co| self.outputs.iter().position(|o| o == co))
            .unwrap_or(0);
        let n = self.outputs.len() as i32;
        let next_idx = (cur_idx as i32 + delta as i32).rem_euclid(n) as usize;
        if next_idx == cur_idx {
            return;
        }
        let target_out = self.outputs[next_idx].clone();
        self.sync_window_preferred_scale(window, &target_out);
        if let Some(zone) = self.window_snap(window) {
            self.snap_window_on_output(window, Some(&target_out), zone);
        } else {
            let old_area = self.usable_work_area_for(cur_out.as_ref());
            let new_area = self.usable_work_area_for(Some(&target_out));
            let loc = self.space.element_location(window).unwrap_or(old_area.loc);
            let tb_h = if self.window_has_ssd(window) {
                self.theme.geometry.titlebar_height.max(26) as i32
            } else {
                0
            };
            let rel_x = (loc.x - old_area.loc.x).max(0);
            let rel_y = (loc.y - old_area.loc.y).max(tb_h);
            let size = window.geometry().size;
            let nx = (new_area.loc.x + rel_x)
                .min((new_area.loc.x + new_area.size.w - size.w.max(160)).max(new_area.loc.x));
            let ny = (new_area.loc.y + rel_y)
                .clamp(new_area.loc.y + tb_h, (new_area.loc.y + new_area.size.h - 48).max(new_area.loc.y + tb_h));
            self.space.map_element(window.clone(), Point::from((nx, ny)), true);
        }
        self.notify_shell("windows_changed");
        self.mark_dirty();
    }

    pub fn unmaximize_or_minimize_window(&mut self, window: &Window) {
        match self.window_snap(window) {
            Some(SnapZone::Maximize) => {
                self.snap_window(window, SnapZone::Maximize);
            }
            Some(SnapZone::TopLeft) => {
                self.snap_window(window, SnapZone::Left);
            }
            Some(SnapZone::TopRight) => {
                self.snap_window(window, SnapZone::Right);
            }
            Some(SnapZone::Left) => {
                self.snap_window(window, SnapZone::BottomLeft);
            }
            Some(SnapZone::Right) => {
                self.snap_window(window, SnapZone::BottomRight);
            }
            Some(SnapZone::BottomLeft | SnapZone::BottomRight) => {
                let out = self.output_for_window(window);
                let area = self.usable_work_area_for(out.as_ref());
                let tb_h = if self.window_has_ssd(window) {
                    self.theme.geometry.titlebar_height.max(26) as i32
                } else {
                    0
                };
                if let Some(key) = Self::window_key(window) {
                    let restore = self
                        .window_meta
                        .get_mut(&key)
                        .and_then(|m| {
                            m.snap = None;
                            m.saved_geometry.take()
                        })
                        .unwrap_or_else(|| {
                            Rectangle::new(
                                (area.loc.x + 80, area.loc.y + tb_h + 48).into(),
                                ((area.size.w * 2) / 3, (area.size.h * 2) / 3).into(),
                            )
                        });
                    if let Some(toplevel) = window.toplevel() {
                        toplevel.with_pending_state(|s| {
                            s.states.unset(xdg_toplevel::State::Maximized);
                            s.size = Some(restore.size);
                        });
                        let serial = toplevel.send_configure();
                        if let Some(meta) = self.window_meta.get_mut(&key) {
                            meta.pending_location = Some((serial, restore.loc, Instant::now()));
                        }
                    }
                    self.notify_shell("windows_changed");
                    self.mark_dirty();
                }
            }
            None => {
                self.minimize_window(window);
            }
        }
    }

    pub fn smart_keyboard_snap(&mut self, window: &Window, requested: SnapZone) {
        let cur = self.window_snap(window);
        match (cur, requested) {
            (Some(SnapZone::Left), SnapZone::Maximize) => {
                self.snap_window(window, SnapZone::TopLeft);
            }
            (Some(SnapZone::Right), SnapZone::Maximize) => {
                self.snap_window(window, SnapZone::TopRight);
            }
            (Some(SnapZone::BottomLeft), SnapZone::Maximize) => {
                self.snap_window(window, SnapZone::Left);
            }
            (Some(SnapZone::BottomRight), SnapZone::Maximize) => {
                self.snap_window(window, SnapZone::Right);
            }
            (Some(SnapZone::Left), SnapZone::Left) if self.outputs.len() > 1 => {
                self.move_window_to_monitor(window, -1);
                let out = self.output_for_window(window);
                self.snap_window_on_output(window, out.as_ref(), SnapZone::Right);
            }
            (Some(SnapZone::Right), SnapZone::Right) if self.outputs.len() > 1 => {
                self.move_window_to_monitor(window, 1);
                let out = self.output_for_window(window);
                self.snap_window_on_output(window, out.as_ref(), SnapZone::Left);
            }
            _ => {
                self.snap_window(window, requested);
            }
        }
    }

    pub fn set_window_fullscreen(&mut self, window: &Window, output: Option<&Output>, fullscreen: bool) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let key = Self::surface_key(toplevel.wl_surface());
        let out = output
            .cloned()
            .or_else(|| self.output_for_window(window))
            .or_else(|| self.primary_output());
        let out_geo = self.output_geometry_or_default(out.as_ref());

        if fullscreen {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                if meta.fullscreen_saved_ssd.is_some() {
                    return;
                }
                if meta.saved_geometry.is_none() {
                    if let Some(loc) = self.space.element_location(window) {
                        meta.saved_geometry = Some(Rectangle::new(loc, window.geometry().size));
                    }
                }
                meta.fullscreen_saved_ssd = Some(meta.ssd);
                meta.ssd = false;
                meta.snap = Some(SnapZone::Maximize);
            }
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(out_geo.size);
            });
            let serial = toplevel.send_configure();
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.pending_location = Some((serial, out_geo.loc, Instant::now()));
            }
        } else {
            let restore = self.window_meta.get_mut(&key).and_then(|meta| {
                if let Some(prev_ssd) = meta.fullscreen_saved_ssd.take() {
                    meta.ssd = prev_ssd;
                }
                meta.snap = None;
                meta.saved_geometry.take()
            });
            let area = self.usable_work_area_for(out.as_ref());
            let tb_h = if self.window_has_ssd(window) {
                self.theme.geometry.titlebar_height.max(26) as i32
            } else {
                0
            };
            let restore = restore.unwrap_or_else(|| {
                Rectangle::new(
                    (area.loc.x + 80, area.loc.y + tb_h + 48).into(),
                    ((area.size.w * 2) / 3, (area.size.h * 2) / 3).into(),
                )
            });
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.states.unset(xdg_toplevel::State::Maximized);
                state.size = Some(restore.size);
            });
            let serial = toplevel.send_configure();
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.pending_location = Some((serial, restore.loc, Instant::now()));
            }
        }
        self.notify_shell("windows_changed");
        self.mark_dirty();
    }

    pub fn lower_window(&mut self, window: &Window) {
        let others: Vec<Window> = self
            .space
            .elements()
            .filter(|w| *w != window)
            .cloned()
            .collect();
        for w in others {
            self.space.raise_element(&w, false);
        }
        self.mark_dirty();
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
    /// has a visible, unoccluded Left+Right (or quadrant) snap pair on the active desktop.
    pub fn snap_group_on_output(
        &self,
        output: &Output,
    ) -> Option<(i32, i32, i32, Window, Window)> {
        let out_name = output.name();
        let area = self.usable_work_area_for(Some(output));
        let ratio = self.snap_split_ratio_for(Some(output));
        let split_w = ((area.size.w as f32) * ratio).round() as i32;
        let div_x = area.loc.x + split_w;
        let seam_rect = Rectangle::new((div_x - 5, area.loc.y).into(), (10, area.size.h).into());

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
                Some(SnapZone::Left | SnapZone::TopLeft | SnapZone::BottomLeft)
                    if left_win.is_none() =>
                {
                    left_win = Some(w.clone());
                }
                Some(SnapZone::Right | SnapZone::TopRight | SnapZone::BottomRight)
                    if right_win.is_none() =>
                {
                    right_win = Some(w.clone());
                }
                _ => {
                    if left_win.is_none() || right_win.is_none() {
                        if let Some(loc) = self.space.element_location(w) {
                            let geo = w.geometry();
                            let outer = if self.window_has_ssd(w) {
                                crate::decorations::compute_titlebar_layout(loc, geo.size, &self.theme).outer
                            } else {
                                Rectangle::new(loc, geo.size)
                            };
                            if outer.overlaps(seam_rect) {
                                return None;
                            }
                        }
                    }
                }
            }
            if left_win.is_some() && right_win.is_some() {
                break;
            }
        }
        let (lw, rw) = (left_win?, right_win?);
        Some((div_x, area.loc.y, area.size.h, lw, rw))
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

    pub fn focus_window_no_raise(&mut self, window: &Window, serial: Serial) {
        if self.is_screen_locked() {
            return;
        }
        if let Some(key) = Self::window_key(window) {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                let wid = meta.id;
                self.window_mru.retain(|&id| id != wid);
                self.window_mru.insert(0, wid);
            }
        }
        if let Some(toplevel) = window.toplevel() {
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, Some(toplevel.wl_surface().clone()), serial);
            }
        }
        self.refresh_toplevel_activation();
        self.notify_shell("windows_changed");
    }

    pub fn focus_window(&mut self, window: &Window, serial: Serial) {
        if self.is_screen_locked() {
            return;
        }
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
                let dir = if d > self.active_desktop { 1i8 } else { -1i8 };
                self.active_desktop = d;
                self.snap_preview = None;
                if self.theme.effects.animation_ms > 0 {
                    self.desktop_slide_anim = Some((Instant::now(), dir));
                }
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
                desktop: w.desktop,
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
        } else if (lx <= edge && ly >= h - corner) || (ly >= h - edge && lx <= corner) {
            Some(SnapZone::BottomLeft)
        } else if (lx >= w - edge && ly >= h - corner) || (ly >= h - edge && lx >= w - corner) {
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
        let key = Self::surface_key(toplevel.wl_surface());
        // Exit fullscreen cleanly before snapping so SSD and fullscreen state never desync.
        if self.window_is_fullscreen(window) {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                if let Some(prev_ssd) = meta.fullscreen_saved_ssd.take() {
                    meta.ssd = prev_ssd;
                }
                meta.snap = None;
            }
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            });
        }
        let outer = self.snap_zone_outer_rect_for(output, zone);
        let has_ssd = self.window_has_ssd(window);
        let tb_h = if has_ssd {
            self.theme.geometry.titlebar_height.max(26) as i32
        } else {
            0
        };
        let bw = if has_ssd {
            self.theme.geometry.border_width.max(1) as i32
        } else {
            0
        };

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
                ssd: false,
                snap: None,
                saved_geometry: None,
                minimized: false,
                desktop: self.active_desktop,
                sticky: false,
                rules_applied: false,
                initial_clamped: false,
                pending_center: false,
                fullscreen_saved_ssd: None,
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
            self.mark_dirty();
            self.notify_shell("windows_changed");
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
        self.mark_dirty();
        self.notify_shell("windows_changed");
    }

    pub fn unsnap_for_drag(
        &mut self,
        window: &Window,
        pointer_loc: Point<f64, Logical>,
        from_titlebar: bool,
    ) -> Point<i32, Logical> {
        let Some(toplevel) = window.toplevel() else {
            return self.space.element_location(window).unwrap_or_default();
        };
        let key = Self::surface_key(toplevel.wl_surface());
        if self.window_is_fullscreen(window) {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                if let Some(prev_ssd) = meta.fullscreen_saved_ssd.take() {
                    meta.ssd = prev_ssd;
                }
            }
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            });
        }
        let tb_h = if self.window_has_ssd(window) {
            self.theme.geometry.titlebar_height.max(26) as i32
        } else {
            0
        };
        let old_loc = self.space.element_location(window).unwrap_or_default();
        let old_size = window.geometry().size;
        let out = self.output_at(pointer_loc);
        let area = self.usable_work_area_for(out.as_ref());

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

            let ratio_x = if old_size.w > 0 {
                ((pointer_loc.x - old_loc.x as f64) / old_size.w as f64).clamp(0.05, 0.95)
            } else {
                0.5
            };
            let grab_off_x = (restore_size.w as f64 * ratio_x)
                .round()
                .clamp(24.0, (restore_size.w - 24).max(24) as f64) as i32;
            let new_x = (pointer_loc.x.round() as i32 - grab_off_x)
                .clamp(area.loc.x - restore_size.w + 80, area.loc.x + area.size.w - 80);

            let new_y = if from_titlebar {
                (pointer_loc.y.round() as i32 + tb_h / 2).max(area.loc.y + tb_h + 2)
            } else {
                let ratio_y = if old_size.h > 0 {
                    ((pointer_loc.y - old_loc.y as f64) / old_size.h as f64).clamp(0.05, 0.90)
                } else {
                    0.2
                };
                let grab_off_y = (restore_size.h as f64 * ratio_y).round() as i32;
                (pointer_loc.y.round() as i32 - grab_off_y).clamp(
                    area.loc.y + tb_h + 2,
                    (area.loc.y + area.size.h - 40).max(area.loc.y + tb_h + 2),
                )
            };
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
        // Ensure Nix user profile bin directories are on PATH even when the very first
        // package was installed via `vexel-store` after session login.
        if let Ok(home) = std::env::var("HOME") {
            let cur_path = std::env::var("PATH").unwrap_or_default();
            let mut extra: Vec<String> = Vec::new();
            for rel in [".nix-profile/bin", ".local/state/nix/profiles/profile/bin"] {
                let p = PathBuf::from(&home).join(rel);
                if p.is_dir() {
                    let s = p.to_string_lossy().into_owned();
                    if !cur_path.split(':').any(|part| part == s) {
                        extra.push(s);
                    }
                }
            }
            if !extra.is_empty() {
                if cur_path.is_empty() {
                    cmd.env("PATH", extra.join(":"));
                } else {
                    cmd.env("PATH", format!("{}:{cur_path}", extra.join(":")));
                }
            }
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
        if let Some(cmd_line) = self.greeter_cmd.clone() {
            self.spawn_greeter_process(&cmd_line);
            return;
        }
        if self.apply_host_theme_sync {
            self.bootstrap_session_daemons();
        }
        // Sync GTK/Qt/xdg-desktop-portal color-scheme AFTER session env is exported to systemd/D-Bus
        self.spawn_theme_sync();
        if !self.auto_spawn_shell {
            return;
        }
        if let Err(err) = self.spawn_shell_process(None) {
            info!(error = %err, "vexel-shell binary not found — run `cargo build` to enable auto-spawned taskbar");
        }
    }

    fn spawn_greeter_process(&mut self, cmd_line: &str) {
        let Some((program, args)) = crate::autostart::parse_desktop_exec(cmd_line) else {
            error!(command = %cmd_line, "invalid --greeter command line — exiting compositor");
            self.request_exit();
            return;
        };

        let bin = if program.starts_with("vexel-") && !program.contains('/') {
            self.resolve_first_party_bin(&program)
        } else {
            PathBuf::from(&program)
        };

        let mut cmd = Command::new(&bin);
        cmd.args(&args);
        cmd.env("XDG_CURRENT_DESKTOP", "VEXEL");
        cmd.env("XDG_SESSION_TYPE", "wayland");
        self.apply_session_env(&mut cmd);

        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                self.greeter_pid = Some(pid);
                info!(bin = %bin.display(), pid, "spawned greeter process");

                let (tx, rx) = calloop_channel::channel::<()>();
                if let Err(err) = self.loop_handle.insert_source(rx, |evt, _, state| {
                    if matches!(evt, calloop_channel::Event::Msg(()) | calloop_channel::Event::Closed) {
                        state.greeter_pid = None;
                        state.request_exit();
                    }
                }) {
                    warn!(error = %err, "failed to register greeter exit channel");
                }

                let _ = std::thread::Builder::new()
                    .name("vexel-greeter-wait".into())
                    .spawn(move || {
                        match child.wait() {
                            Ok(status) => info!(pid, status = %status, "greeter process exited — shutting down compositor"),
                            Err(err) => warn!(pid, error = %err, "failed waiting on greeter process — shutting down compositor"),
                        }
                        let _ = tx.send(());
                    });
            }
            Err(err) => {
                error!(bin = %bin.display(), error = %err, "failed to spawn greeter process — exiting compositor");
                self.request_exit();
            }
        }
    }

    pub fn restart_shell(&mut self, override_bin: Option<&str>) -> Result<String, String> {
        self.spawn_shell_process(override_bin)
    }

    fn pick_free_x11_display() -> String {
        for n in 0..16 {
            let sock = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
            let lock = PathBuf::from(format!("/tmp/.X{n}-lock"));
            if !sock.exists() && !lock.exists() {
                return format!(":{n}");
            }
        }
        ":0".to_string()
    }

    fn bootstrap_session_daemons(&mut self) {
        std::env::set_var("XDG_CURRENT_DESKTOP", "VEXEL");
        std::env::set_var("XDG_SESSION_TYPE", "wayland");

        // 1. Auto-start xwayland-satellite first and briefly wait for its X11 socket
        let x_disp = Self::pick_free_x11_display();
        let x_num = x_disp.trim_start_matches(':');
        if let Ok(child) = Command::new("xwayland-satellite")
            .arg(&x_disp)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .spawn()
        {
            let x_sock = PathBuf::from(format!("/tmp/.X11-unix/X{x_num}"));
            for _ in 0..20 {
                if x_sock.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            std::env::set_var("DISPLAY", &x_disp);
            self.xwayland_display = Some(x_disp.clone());
            self.xwayland_child = Some(child);
            info!(display = %x_disp, "auto-started xwayland-satellite bridge");
        }

        // 2. Export full Wayland (+ XWayland, cursor, Qt/Ozone/Mozilla) session variables to systemd/D-Bus
        let mut dbus_args = vec![
            "--systemd",
            "WAYLAND_DISPLAY",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_TYPE",
            "VEXEL_SESSION_BACKEND",
            "XDG_DATA_DIRS",
            "XCURSOR_THEME",
            "XCURSOR_SIZE",
            "QT_QPA_PLATFORM",
            "QT_QPA_PLATFORMTHEME",
            "NIXOS_OZONE_WL",
            "MOZ_ENABLE_WAYLAND",
        ];
        if self.xwayland_display.is_some() {
            dbus_args.push("DISPLAY");
        }
        if std::env::var_os("SSH_AUTH_SOCK").is_some() {
            dbus_args.push("SSH_AUTH_SOCK");
        }
        let mut dbus_cmd = Command::new("dbus-update-activation-environment");
        dbus_cmd.args(&dbus_args);
        self.apply_session_env(&mut dbus_cmd);
        let _ = dbus_cmd.status();

        // Restart already-running portals in the background so hot-reloading WM never leaves
        // xdg-desktop-portal-wlr/gtk bound to a dead Wayland socket.
        let _ = Command::new("systemctl")
            .args([
                "--user",
                "try-restart",
                "xdg-desktop-portal-wlr.service",
                "xdg-desktop-portal-gtk.service",
                "xdg-desktop-portal.service",
            ])
            .spawn();

        // 3. Auto-start native PolicyKit agent (dev_bin_dir -> sibling -> PATH)
        let polkit_bin = self.resolve_first_party_bin("vexel-polkit");
        let mut polkit_cmd = Command::new(&polkit_bin);
        self.apply_session_env(&mut polkit_cmd);
        if let Ok(child) = polkit_cmd.spawn() {
            self.polkit_child = Some(child);
            info!(bin = %polkit_bin.display(), "auto-started vexel-polkit authentication agent");
        }

        // 4. Run XDG autostart (.desktop) and vexel.kdl `autostart { spawn "..."; }` once per login session
        self.run_session_autostart();
    }

    fn run_session_autostart(&self) {
        // Guard against re-spawning autostart apps when vexel-wm hot-restarts in the same login session
        let marker = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .map(|d| d.join("vexel-autostart.done"));
        if let Some(ref m) = marker {
            if m.exists() {
                info!(marker = %m.display(), "skipping session autostart (already ran in this session)");
                return;
            }
            let _ = fs::write(m, format!("{}\n", std::process::id()));
        }

        for entry in crate::autostart::discover_xdg_autostart() {
            let mut cmd = Command::new(&entry.program);
            cmd.args(&entry.args);
            self.apply_session_env(&mut cmd);
            match cmd.spawn() {
                Ok(child) => {
                    self.track_child(child);
                    info!(
                        desktop = %entry.desktop_file,
                        program = %entry.program,
                        "launched XDG autostart app"
                    );
                }
                Err(err) => warn!(
                    desktop = %entry.desktop_file,
                    program = %entry.program,
                    error = %err,
                    "failed to launch XDG autostart app"
                ),
            }
        }

        for raw in &self.config.autostart {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((prog, args)) = crate::autostart::parse_desktop_exec(trimmed) {
                let mut cmd = Command::new(&prog);
                cmd.args(&args);
                self.apply_session_env(&mut cmd);
                match cmd.spawn() {
                    Ok(child) => {
                        self.track_child(child);
                        info!(command = trimmed, "launched vexel.kdl autostart app");
                    }
                    Err(err) => warn!(
                        command = trimmed,
                        error = %err,
                        "failed to launch vexel.kdl autostart app"
                    ),
                }
            }
        }
    }

    pub fn notify_shell(&self, cmd: &str) {
        if cmd == "theme_changed" || cmd.starts_with("locale_changed") {
            Self::touch_appearance_stamp();
        }
        let _ = self.shell_notify_tx.try_send(cmd.to_string());
    }

    /// Rewrites `<ipc-socket>.state/appearance` so apps watching it with inotify
    /// (`vexel_ui::AppearanceWatcher`) re-query theme/locale only when they really changed.
    fn touch_appearance_stamp() {
        use std::os::unix::fs::PermissionsExt;
        static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = vexel_protocol::ipc::wm_state_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let gen = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let _ = std::fs::write(
            dir.join(vexel_protocol::ipc::APPEARANCE_STAMP_FILE),
            gen.to_string(),
        );
    }

    pub fn spawn_command(&self, cmd: &str) {
        let Some((program, args)) = crate::autostart::parse_desktop_exec(cmd) else {
            return;
        };
        // Resolve first-party VEXEL binaries via dev_bin_dir -> sibling -> PATH
        let resolved = if program.starts_with("vexel-") {
            self.resolve_first_party_bin(&program)
        } else {
            PathBuf::from(&program)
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
        match command.spawn() {
            Ok(child) => {
                self.track_child(child);
                info!(command = cmd, resolved = %resolved.display(), wayland_display = %self.socket_name, "spawned Wayland app");
            }
            Err(err) => warn!(command = cmd, error = %err, "failed to spawn app"),
        }
    }

    pub fn load_theme(&mut self, name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
            || trimmed.contains('\0')
        {
            return Err(format!("invalid theme name: {name:?}"));
        }
        let filename = if trimmed.ends_with(".toml") {
            trimmed.to_string()
        } else {
            format!("{trimmed}.toml")
        };
        let path = self.themes_dir.join(&filename);
        let mut theme = Theme::from_file(&path)
            .map_err(|e| format!("failed to load theme from {}: {e}", path.display()))?;
        self.config.apply_to_theme(&mut theme);
        let display_name = theme.meta.name.clone();
        self.theme = theme;
        self.title_cache.clear();
        self.alt_tab_cache = None;
        self.spawn_theme_sync();
        self.notify_shell("theme_changed");
        Ok(display_name)
    }

    /// Applies the effective XCursor theme to `XCURSOR_THEME` so `CursorAtlas` and newly spawned
    /// Wayland/XWayland clients immediately pick up Bibata / Catppuccin / Adwaita cursor switches.
    pub fn apply_cursor_theme(&self) {
        let preferred = self
            .theme
            .effective_cursor_theme(self.config.cursor_theme.as_deref());
        let resolved = vexel_protocol::select_installed_cursor_theme(&preferred)
            .unwrap_or(preferred);
        let current = std::env::var("XCURSOR_THEME").unwrap_or_default();
        if current != resolved {
            std::env::set_var("XCURSOR_THEME", &resolved);
            crate::cursors::notify_cursor_theme_changed();
            if self.apply_host_theme_sync {
                let mut cmd = Command::new("dbus-update-activation-environment");
                cmd.args(["--systemd", "XCURSOR_THEME"]);
                if let Ok(child) = cmd.spawn() {
                    self.track_child(child);
                }
            }
            info!(cursor_theme = %resolved, "updated active XCursor theme");
        }
    }

    /// Queues GTK/Qt/Portal theme sync on the serialized background worker so theme switches stay instant.
    pub fn spawn_theme_sync(&self) {
        self.apply_cursor_theme();
        let _ = self.theme_sync_tx.try_send((
            self.theme.clone(),
            self.config.color_scheme,
            self.config.cursor_theme.clone(),
            self.apply_host_theme_sync,
        ));
    }

    pub fn apply_pointer_config_to_device(cfg: &PointerConfig, device: &mut LibinputDevice) {
        let is_touchpad = device.config_tap_finger_count() > 0;
        let name_lower = device.name().to_ascii_lowercase();
        let is_trackpoint =
            !is_touchpad && (name_lower.contains("trackpoint") || name_lower.contains("pointing stick"));

        if is_touchpad {
            let _ = device.config_tap_set_enabled(cfg.tap_to_click);
            let _ = device.config_tap_set_drag_enabled(cfg.tap_to_click);
            if device.config_dwt_is_available() {
                let _ = device.config_dwt_set_enabled(cfg.disable_while_typing);
            }
            if device.config_click_methods().contains(&ClickMethod::Clickfinger) {
                let _ = device.config_click_set_method(ClickMethod::Clickfinger);
            }
            if device.config_scroll_has_natural_scroll() {
                let _ = device.config_scroll_set_natural_scroll_enabled(cfg.natural_scroll);
            }
            if device.config_accel_is_available() {
                // Keep adaptive accel on touchpads even when gaming mice request Flat accel
                let _ = device.config_accel_set_profile(AccelProfile::Adaptive);
                let _ = device.config_accel_set_speed(cfg.accel_speed.clamp(-1.0, 1.0));
            }
        } else if is_trackpoint {
            // Enable classic ThinkPad middle-button TrackPoint scrolling out of the box!
            if device.config_scroll_methods().contains(&ScrollMethod::OnButtonDown) {
                let _ = device.config_scroll_set_method(ScrollMethod::OnButtonDown);
            }
            if device.config_accel_is_available() {
                let _ = device.config_accel_set_profile(AccelProfile::Adaptive);
                let _ = device.config_accel_set_speed(cfg.accel_speed.clamp(-1.0, 1.0));
            }
        } else {
            // External mouse: never invert scroll wheel just because laptop touchpad uses natural scroll
            if device.config_scroll_has_natural_scroll() {
                let _ = device.config_scroll_set_natural_scroll_enabled(cfg.mouse_natural_scroll);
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
        self.notify_shell(&format!("osd layout {}", info.active_short));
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

    pub fn window_is_fullscreen(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.fullscreen_saved_ssd.is_some())
            .unwrap_or(false)
    }

    pub fn desired_vrr_for_output(&self, output_name: &str) -> bool {
        match self.vrr_mode {
            VrrMode::Off => false,
            VrrMode::Always => true,
            // Only enable adaptive sync on outputs actively displaying a true Fullscreen window
            // (prevents VRR flicker when maximizing browsers/terminals on 144Hz VA/OLED panels).
            VrrMode::OnDemand => self.space.elements().any(|w| {
                self.window_is_visible(w)
                    && self.window_is_fullscreen(w)
                    && self
                        .output_for_window(w)
                        .map(|o| o.name() == output_name)
                        .unwrap_or(false)
            }),
        }
    }

    #[cfg(test)]
    pub fn desired_vrr_enabled(&self) -> bool {
        match self.vrr_mode {
            VrrMode::Off => false,
            VrrMode::Always => true,
            VrrMode::OnDemand => self
                .space
                .elements()
                .any(|w| self.window_is_visible(w) && self.window_is_fullscreen(w)),
        }
    }

    pub fn reload_config_and_theme(&mut self) -> Result<(), String> {
        let prev_theme = self.config.theme.clone();
        let prev_wallpaper = self.config.wallpaper.clone();
        let prev_scale = self.config.ui_scale;
        let prev_output_scales = self.config.output_scales.clone();
        let prev_input = self.config.input.clone();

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

        let scale_changed = self.config.ui_scale != prev_scale
            || self.config.output_scales != prev_output_scales;
        if scale_changed {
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
        }

        if self.config.theme != prev_theme || self.config.wallpaper != prev_wallpaper {
            self.wallpaper_cache.clear();
            self.blurred_wallpaper_cache.clear();
        }

        self.desktop_count = self.config.desktops.clamp(1, 9).max(self.active_desktop);
        self.night_light_enabled = self.config.night_light_enabled;
        self.night_light_temp_k = self.config.night_light_temp_k.clamp(2500, 6500);
        self.night_light_dirty = true;
        self.vrr_mode = self.config.vrr;
        self.vrr_dirty = true;
        let loc_spec = self.config.locale.as_deref().unwrap_or("auto");
        vexel_i18n::set_locale(loc_spec);
        if self.config.input != prev_input {
            self.apply_input_config();
        }
        self.relayout_outputs();
        self.notify_shell("reload_config");
        self.notify_shell(&format!("locale_changed {}", vexel_i18n::configured_locale()));
        self.mark_dirty();
        Ok(())
    }

    pub fn touch_activity(&mut self) {
        self.last_user_activity = Instant::now();
        if self.dpms_off {
            self.dpms_off = false;
            self.dpms_dirty = true;
            self.mark_dirty();
        }
    }

    pub fn check_idle_lock(&mut self) {
        if self.is_greeter_mode() {
            return;
        }
        if self.has_active_idle_inhibitor() {
            self.last_user_activity = Instant::now();
            return;
        }
        // Automatically power off monitors (DPMS) 30s after idle while screen is locked
        // to save ThinkPad battery and protect OLED panels.
        if self.is_screen_locked() {
            if !self.dpms_off && self.last_user_activity.elapsed() >= Duration::from_secs(30) {
                info!("screen locked and idle for 30s — powering off displays (DPMS)");
                self.dpms_off = true;
                self.dpms_dirty = true;
            }
            return;
        }
        let Some(secs) = self.config.idle_lock_secs.filter(|&s| s >= 15) else {
            return;
        };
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
                let key = Self::surface_key(surface);
                let meta = self.window_meta.get(&key);
                let (title, app_id) = Self::window_title_and_app_id(win);
                let minimized = meta.map(|m| m.minimized).unwrap_or(false);
                let output_name = self
                    .output_for_window(win)
                    .map(|o| o.name())
                    .unwrap_or_else(|| "winit-0".to_string());

                let loc = self.space.element_location(win).unwrap_or_default();
                let geo = win.geometry();
                let tb_h = if self.window_has_ssd(win) {
                    self.theme.geometry.titlebar_height.max(26) as i32
                } else {
                    0
                };
                Some(WindowInfo {
                    id: meta.map(|m| m.id).unwrap_or_else(|| key.protocol_id() as u64),
                    app_id,
                    title,
                    output: output_name,
                    desktop: meta.map(|m| m.desktop.clamp(1, 9)).unwrap_or(1),
                    focused: !minimized && focused.as_ref().map(|s| s == surface).unwrap_or(false),
                    minimized,
                    sticky: meta.map(|m| m.sticky).unwrap_or(false),
                    snap: meta.and_then(|m| m.snap),
                    x: loc.x,
                    y: loc.y - tb_h,
                    width: geo.size.w.max(0),
                    height: (geo.size.h + tb_h).max(0),
                })
            })
            .collect();

        list.sort_by_key(|w| w.id);
        list
    }

    pub fn list_layer_surface_infos(&self) -> Vec<LayerSurfaceInfo> {
        let mut out = Vec::new();
        let layers = [
            (Layer::Background, "background"),
            (Layer::Bottom, "bottom"),
            (Layer::Top, "top"),
            (Layer::Overlay, "overlay"),
        ];
        for output in &self.outputs {
            let out_name = output.name();
            let out_geo = self.output_geometry_or_default(Some(output));
            let map = layer_map_for_output(output);
            for (layer_kind, layer_name) in layers {
                for layer in map.layers_on(layer_kind) {
                    let geo = map.layer_geometry(layer).unwrap_or_default();
                    let exclusive_zone = match layer.cached_state().exclusive_zone {
                        ExclusiveZone::Exclusive(px) => px as i32,
                        ExclusiveZone::Neutral => 0,
                        ExclusiveZone::DontCare => -1,
                    };
                    out.push(LayerSurfaceInfo {
                        output: out_name.clone(),
                        namespace: layer.namespace().to_string(),
                        layer: layer_name.to_string(),
                        x: out_geo.loc.x + geo.loc.x,
                        y: out_geo.loc.y + geo.loc.y,
                        width: geo.size.w,
                        height: geo.size.h,
                        exclusive_zone,
                    });
                }
            }
        }
        out
    }

    /// Compositor PSS in KiB, re-read from `/proc/self/smaps_rollup` at most every 2 s.
    pub fn current_pss_kib(&self) -> u64 {
        static LAST_SAMPLE_MS: AtomicU64 = AtomicU64::new(0);
        let now_ms = self.start_time.elapsed().as_millis() as u64 + 1;
        let last = LAST_SAMPLE_MS.load(Ordering::Relaxed);
        if last == 0 || now_ms.saturating_sub(last) >= 2000 {
            LAST_SAMPLE_MS.store(now_ms, Ordering::Relaxed);
            let kib = read_self_pss_kib();
            if kib > 0 {
                self.wm_pss_kib.store(kib, Ordering::Relaxed);
            }
        }
        self.wm_pss_kib.load(Ordering::Relaxed)
    }

    pub fn debug_snapshot(&mut self) -> DebugSnapshot {
        let windows = self.list_window_infos();
        let focused_window_id = windows.iter().find(|w| w.focused).map(|w| w.id);
        let stats = SystemStats {
            wm_pss_kib: self.current_pss_kib(),
            active_theme: self.theme.meta.id.clone(),
            ui_scale: self.theme.typography.ui_scale,
            window_count: self.space.elements().count(),
        };
        let locale = LocaleStateInfo {
            configured: vexel_i18n::configured_locale(),
            active: vexel_i18n::current_locale(),
        };
        DebugSnapshot {
            compositor: "vexel-wm".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            uptime_ms: self.start_time.elapsed().as_millis() as u64,
            wayland_socket: self.socket_name.clone(),
            ipc_socket: vexel_protocol::ipc::default_socket_path()
                .display()
                .to_string(),
            xwayland_display: self.xwayland_display.clone(),
            greeter_mode: self.is_greeter_mode(),
            session_locked: self.session_lock.is_some(),
            dpms_off: self.dpms_off,
            lid_closed: self.lid_closed,
            damage_generation: self.damage_generation,
            pointer_x: self.pointer_location.x,
            pointer_y: self.pointer_location.y,
            focused_window_id,
            window_mru: self.window_mru.clone(),
            dev_bin_dir: self.dev_bin_dir.as_ref().map(|p| p.display().to_string()),
            shell_pid: self.shell_child.as_ref().map(|c| c.id()),
            stats,
            desktops: self.desktop_state_info(),
            locale,
            keyboard_layout: self.keyboard_layout_info(),
            night_light: self.night_light_info(),
            outputs: self.list_output_infos(),
            windows,
            layer_surfaces: self.list_layer_surface_infos(),
        }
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
                | IpcMethod::DebugDump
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
                    wm_pss_kib: self.current_pss_kib(),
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
            IpcMethod::SetOutputConfig {
                name,
                x,
                y,
                transform,
                primary,
                width,
                height,
                refresh_mhz,
            } => {
                if self.apply_output_config(&name, x, y, transform, primary, width, height, refresh_mhz) {
                    info!(output = %name, ?x, ?y, ?transform, ?primary, "updated output config via IPC");
                    IpcResponse::ok(req.id, json!({ "output": name, "applied": true }))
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
                if self.is_greeter_mode() {
                    return IpcResponse::err(req.id, -32003, "disabled in greeter mode");
                }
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
                    const MAX_CLIPBOARD_PNG_BYTES: u64 = 16 * 1024 * 1024;
                    match std::fs::metadata(&path) {
                        Ok(meta) if meta.len() > MAX_CLIPBOARD_PNG_BYTES => IpcResponse::err(
                            req.id,
                            -32602,
                            "png_path exceeds 16 MiB clipboard limit",
                        ),
                        Ok(_) => match std::fs::read(&path) {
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
                        },
                        Err(e) => IpcResponse::err(req.id, -32000, format!("stat png failed: {e}")),
                    }
                } else {
                    IpcResponse::err(req.id, -32602, "missing text or png_path")
                }
            }
            IpcMethod::RestartShell { bin } => {
                if self.is_greeter_mode() {
                    return IpcResponse::err(req.id, -32003, "disabled in greeter mode");
                }
                match self.restart_shell(bin.as_deref()) {
                    Ok(path) => IpcResponse::ok(req.id, json!({ "restarted": true, "bin": path })),
                    Err(msg) => IpcResponse::err(req.id, -32000, msg),
                }
            }
            IpcMethod::SetDevBinDir { dir } => {
                if self.is_greeter_mode() {
                    return IpcResponse::err(req.id, -32003, "disabled in greeter mode");
                }
                match dir {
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
                }
            }
            IpcMethod::DebugDump => {
                IpcResponse::ok(req.id, serde_json::to_value(self.debug_snapshot()).unwrap())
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
        let key = Self::surface_key(surface.wl_surface());
        let id = self.next_window_id;
        self.next_window_id += 1;

        // Per the Wayland xdg-shell / xdg-decoration spec, clients that do NOT bind
        // `zxdg_toplevel_decoration_v1` (e.g. Firefox, GTK3/GTK4/libadwaita, Chromium CSD)
        // draw their own Client-Side Decorations. Clients that support SSD bind
        // `xdg-decoration` and get `ssd = true` via `XdgDecorationHandler::new_decoration`.
        self.window_meta.insert(
            key,
            WindowMeta {
                id,
                ssd: false,
                snap: None,
                saved_geometry: None,
                minimized: false,
                desktop: self.active_desktop,
                sticky: false,
                rules_applied: false,
                initial_clamped: false,
                pending_center: false,
                fullscreen_saved_ssd: None,
                pending_location: None,
                last_acked_serial: None,
            },
        );

        let target_out = self.active_output();
        let area = self.usable_work_area_for(target_out.as_ref());
        let tb_h = self.theme.geometry.titlebar_height.max(26) as i32;
        let scale_f64 = target_out
            .as_ref()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or_else(|| self.output_scale_f64());
        Self::set_surface_tree_preferred_scale(surface.wl_surface(), scale_f64);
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
                if geo.w <= 0 || geo.h <= 0 {
                    if let Some(meta) = self.window_meta.get_mut(&key) {
                        meta.pending_center = true;
                    }
                } else {
                    let w = rule.width.unwrap_or(geo.w);
                    let h = rule.height.unwrap_or(geo.h);
                    let tb_h = if self.window_has_ssd(window) {
                        self.theme.geometry.titlebar_height.max(26) as i32
                    } else {
                        0
                    };
                    let cx = area.loc.x + ((area.size.w - w) / 2).max(0);
                    let cy = area.loc.y + tb_h + ((area.size.h - h - tb_h) / 2).max(0);
                    self.space.map_element(window.clone(), Point::from((cx, cy)), true);
                }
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

            // On first real non-zero geometry commit: center transient dialogs over parent,
            // fulfill deferred `center=true` rules, and clamp floating windows into work area.
            let key = Self::surface_key(surface);
            let geo_size = window.geometry().size;
            if geo_size.w > 0 && geo_size.h > 0 {
                let (needs_clamp, wants_center, is_snapped) = self
                    .window_meta
                    .get(&key)
                    .map(|m| (!m.initial_clamped, m.pending_center, m.snap.is_some()))
                    .unwrap_or((false, false, false));
                if needs_clamp && !is_snapped {
                    if let Some(meta) = self.window_meta.get_mut(&key) {
                        meta.initial_clamped = true;
                        meta.pending_center = false;
                    }
                    let out = self.output_for_window(&window).or_else(|| self.active_output());
                    let area = self.usable_work_area_for(out.as_ref());
                    let tb_h = if self.window_has_ssd(&window) {
                        self.theme.geometry.titlebar_height.max(26) as i32
                    } else {
                        0
                    };

                    let parent_wl = with_states(surface, |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().unwrap().parent.clone())
                    });
                    let mut target = self.space.element_location(&window).unwrap_or(area.loc);
                    if let Some(pwl) = parent_wl {
                        if let Some(parent_win) = self
                            .space
                            .elements()
                            .find(|w| w.toplevel().map(|t| t.wl_surface() == &pwl).unwrap_or(false))
                            .cloned()
                        {
                            if let Some(ploc) = self.space.element_location(&parent_win) {
                                let psize = parent_win.geometry().size;
                                target.x = ploc.x + (psize.w - geo_size.w) / 2;
                                target.y = ploc.y + (psize.h - geo_size.h) / 2;
                            }
                        }
                    } else if wants_center {
                        target.x = area.loc.x + (area.size.w - geo_size.w) / 2;
                        target.y = area.loc.y + tb_h + (area.size.h - geo_size.h - tb_h) / 2;
                    }

                    let max_x = (area.loc.x + area.size.w - geo_size.w).max(area.loc.x);
                    let min_y = area.loc.y + tb_h;
                    let max_y = (area.loc.y + area.size.h - geo_size.h).max(min_y);
                    target.x = target.x.clamp(area.loc.x, max_x);
                    target.y = target.y.clamp(min_y, max_y);
                    self.space.map_element(window.clone(), target, true);
                }
            }

            // Atomically apply deferred snap/maximize move on the exact commit matching configure!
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

impl Drop for VexelState {
    fn drop(&mut self) {
        if let Some(pid) = self.greeter_pid.take() {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        for slot in [&mut self.shell_child, &mut self.xwayland_child, &mut self.polkit_child] {
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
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
    if h.len() != 6 || !h.is_ascii() {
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
        let theme = Theme::from_file(themes_dir.join("catppuccin-frappe.toml")).unwrap();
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
            None,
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

    #[test]
    fn greeter_mode_blocks_spawn_and_requests_clean_exit() {
        let (mut event_loop, mut display, mut state) = make_test_state();
        state.greeter_cmd = Some("true".into());
        assert!(state.is_greeter_mode());
        assert!(!state.should_exit);

        let spawn_resp = state.handle_ipc_request(IpcRequest::new(
            1,
            IpcMethod::Spawn {
                command: "vexel-term".into(),
            },
        ));
        assert!(spawn_resp.error.is_some());

        let restart_resp = state.handle_ipc_request(IpcRequest::new(
            2,
            IpcMethod::RestartShell { bin: None },
        ));
        assert!(restart_resp.error.is_some());

        let kb_resp = state.handle_ipc_request(IpcRequest::new(3, IpcMethod::GetKeyboardLayout));
        assert!(kb_resp.result.is_some());

        state.spawn_shell_if_enabled();
        for _ in 0..50 {
            let _ = event_loop.dispatch(Some(Duration::from_millis(10)), &mut state);
            if state.should_exit {
                break;
            }
        }
        assert!(state.should_exit, "compositor should exit promptly once greeter command terminates");
        let _ = &mut display;
    }

    #[test]
    fn debug_dump_returns_full_compositor_snapshot() {
        let (_event_loop, _display, mut state) = make_test_state();
        let gen_before = state.damage_generation;
        let resp = state.handle_ipc_request(IpcRequest::new(42, IpcMethod::DebugDump));
        assert!(resp.error.is_none());
        assert_eq!(state.damage_generation, gen_before, "DebugDump should not mark damage dirty");
        let snap: DebugSnapshot = serde_json::from_value(resp.result.unwrap()).unwrap();
        assert_eq!(snap.compositor, "vexel-wm");
        assert!(!snap.outputs.is_empty());
        assert_eq!(snap.desktops.active, 1);
    }
}
