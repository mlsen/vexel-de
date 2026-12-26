mod daemons;
mod ipc;
mod night_light_memory;
mod outputs;
pub(crate) mod placement;
pub(crate) mod session;

use std::collections::{HashMap, HashSet, VecDeque};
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
            element::{
                memory::MemoryRenderBuffer, solid::SolidColorBuffer, texture::TextureBuffer,
            },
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
        wayland_protocols::{
            ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
            xdg::shell::server::xdg_toplevel,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason, ObjectId},
            protocol::wl_surface::WlSurface,
            Client, Display, DisplayHandle, Resource,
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
        drm_syncobj::DrmSyncobjState,
        foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListState},
        fractional_scale::{with_fractional_scale, FractionalScaleManagerState},
        idle_inhibit::IdleInhibitManagerState,
        idle_notify::IdleNotifierState,
        input_method::InputMethodManagerState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        security_context::SecurityContextState,
        selection::{
            data_device::DataDeviceState, primary_selection::PrimarySelectionState,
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
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xdg_foreign::XdgForeignState,
    },
};
use tracing::{error, info, warn};
use vexel_protocol::{
    ColorSchemePreference, DebugSnapshot, DesktopStateInfo, IpcMethod, IpcRequest, IpcResponse,
    KeyboardLayoutInfo, LayerSurfaceInfo, LocaleStateInfo, NightLightInfo, NightLightMethod,
    PointerConfig, SnapZone, SystemStats, Theme, VexelConfig, VrrMode, WindowInfo,
};
use vexel_ui::TextEngine;

use self::placement::{fit_floating_rect, Placement};
use crate::image_capture::{register_image_capture_globals, CaptureSession};
use crate::protocols::{register_extra_protocols, ActiveToplevelDrag};
use crate::screencopy::{register_screencopy_global, PendingScreencopy};

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// Set for clients that connected through a wp_security_context_v1 listener
    /// (Flatpak and other sandboxes). Such clients never see privileged globals.
    pub security_context: Option<smithay::wayland::security_context::SecurityContext>,
}

/// `true` for ordinary session clients, `false` for sandboxed ones. Used as the
/// global filter for every protocol that exposes other clients' data or input.
pub fn client_is_trusted(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_none_or(|data| data.security_context.is_none())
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
    /// Snap zone the window sat in when it went fullscreen; leaving fullscreen
    /// puts it back there (a maximized browser stays maximized after F11).
    pub fullscreen_saved_snap: Option<SnapZone>,
    /// Deferred atomic move applied on the exact wl_surface.commit that acks `serial`!
    pub pending_location: Option<(smithay::utils::Serial, Point<i32, Logical>, Instant)>,
    pub last_acked_serial: Option<smithay::utils::Serial>,
    /// Minimized by "show desktop", which brings it back again.
    pub hidden_by_show_desktop: bool,
    /// Being resized at its left or upper edge (see [`ResizeAnchor`]).
    pub resize_anchor: Option<ResizeAnchor>,
    pub foreign_handle: Option<ForeignToplevelHandle>,
    pub last_foreign_title: String,
    pub last_foreign_app_id: String,
}

/// What a program shows under the pointer while something is dragged out of it.
#[derive(Debug, Clone)]
pub struct DndIcon {
    pub surface: WlSurface,
    /// From the pointer to the upper left corner, as the program has moved it so far.
    pub offset: Point<i32, Logical>,
}

/// The edges that stay put while a window is resized at the opposite ones. Its position
/// follows from the size the client really has, on every commit, until the client took over
/// the last size it was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeAnchor {
    /// The right edge (resized at the left one).
    pub right: Option<i32>,
    /// The lower edge (resized at the upper one).
    pub bottom: Option<i32>,
    /// The configure with the final size, once the button is released.
    pub until: Option<Serial>,
}

impl ResizeAnchor {
    pub fn location(
        &self,
        loc: Point<i32, Logical>,
        size: Size<i32, Logical>,
    ) -> Point<i32, Logical> {
        Point::from((
            self.right.map_or(loc.x, |right| right - size.w),
            self.bottom.map_or(loc.y, |bottom| bottom - size.h),
        ))
    }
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
    /// Frosted Fluent: the backdrop lives in its own texture (`TitlebarTextCache::backdrop`),
    /// so this canvas leaves the titlebar fill transparent.
    pub frosted: bool,
}

/// Cache key of the frosted titlebar backdrop: only this layer depends on the window position,
/// so dragging a window re-samples the blurred wallpaper without redrawing title, icon or buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleBackdropKey {
    pub width: i32,
    pub height: i32,
    pub focused: bool,
    pub rounded: bool,
    pub scale_milli: u32,
    /// Quantized (x/32, y/32) canvas position.
    pub pos_q: (i32, i32),
    /// The blurred wallpaper sampled (also covers theme and wallpaper switches).
    pub wallpaper: WallpaperCacheKey,
}

pub struct TitleBackdrop {
    pub key: TitleBackdropKey,
    pub buffer: TextureBuffer<GlesTexture>,
}

#[derive(Default)]
pub struct ActiveSessionLock {
    pub surfaces: HashMap<String, LockSurface>,
    /// The `ext_session_lock_v1` holding the lock. It is dead once its client is gone
    /// (lock screen crashed): the session stays locked, but a new locker may take over.
    pub locker: Option<ExtSessionLockV1>,
}

pub struct PendingScreenshot {
    /// Keep the exact monitor named in the reply. A connector name can be reused.
    pub output: Output,
    pub path: PathBuf,
    requested: Instant,
}

impl ActiveSessionLock {
    /// The client that locked the session is still connected.
    pub fn locker_alive(&self) -> bool {
        self.locker.as_ref().is_some_and(|l| l.is_alive())
    }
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
    pub backdrop: Option<TitleBackdrop>,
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
    pub xdg_activation_state: XdgActivationState,
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    pub idle_notifier_state: IdleNotifierState<VexelState>,
    pub foreign_toplevel_list: ForeignToplevelListState,
    /// xdg-foreign: apps export their window, the file chooser portal's
    /// picker imports it and becomes a dialog of that window.
    pub xdg_foreign: XdgForeignState,
    /// Surfaces whose `wp_tearing_control_v1` hint is `async`. Only recorded: smithay 0.7's
    /// DrmCompositor has no async page flips, so every frame is still presented with vsync.
    pub tearing_surfaces: HashSet<WindowKey>,
    pub tearing_control_bound: HashSet<WindowKey>,
    /// Toplevel drags registered per wl_data_source, waiting for their DnD grab.
    pub toplevel_drags: HashMap<ObjectId, ActiveToplevelDrag>,
    /// The toplevel drag whose DnD grab is currently running.
    pub active_toplevel_drag: Option<ActiveToplevelDrag>,
    /// The picture a program shows of what is being dragged.
    pub dnd_icon: Option<DndIcon>,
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
    /// The window that records a key combination (Settings): while it has the keyboard, bound
    /// combinations go to it.
    pub shortcut_capture: Option<WlSurface>,
    /// Tracks currently pressed keycodes so nested window focus-loss can release stuck modifiers!
    pub pressed_keys: Vec<smithay::input::keyboard::Keycode>,
    /// The held volume or brightness key and the timer that repeats it.
    pub media_key_repeat: Option<(
        smithay::input::keyboard::Keycode,
        smithay::reexports::calloop::RegistrationToken,
    )>,
    /// Tracked libinput devices (DRM/KMS session) so PointerConfig changes apply live.
    pub libinput_devices: Vec<LibinputDevice>,
    /// Night-Light (DRM CRTC Gamma-LUT) & Variable Refresh Rate (VRR) runtime state
    pub night_light_enabled: bool,
    pub night_light_temp_k: u32,
    pub night_light_dirty: bool,
    /// Set by the DRM backend after applying the gamma LUT; stays `Unsupported` when nested.
    pub night_light_method: NightLightMethod,
    pub vrr_mode: VrrMode,
    pub vrr_dirty: bool,
    pub last_vrr_active: bool,
    /// Bare-metal DPMS screen blanking & laptop lid clamshell state
    pub dpms_off: bool,
    pub dpms_dirty: bool,
    pub lid_closed: bool,
    /// The built-in panel while the lid is closed and another monitor is in use, with its
    /// place in `outputs`: it is not part of the desktop then (see `sync_lid_outputs`).
    pub parked_outputs: Vec<(usize, Output)>,
    /// `dpms_off` was set because the last monitor in use went away behind a closed lid.
    pub blanked_behind_lid: bool,

    /// Active virtual desktop (1..=desktop_count)
    pub active_desktop: u8,
    pub desktop_count: u8,
    /// Per-output split ratio (0.25..=0.75, default 0.5) for 50/50 Snap-Groups
    pub snap_split_ratio: HashMap<String, f32>,
    pub snap_divider_buf: SolidColorBuffer,
    pub snap_divider_hovered: Option<String>,
    /// Active ext-session-lock-v1 lock (when Some, ONLY lock surfaces are rendered/focused!)
    pub session_lock: Option<ActiveSessionLock>,
    /// Last time a replacement lock screen was started because the locker died.
    pub lock_respawned_at: Option<Instant>,
    /// Surfaces holding a zwp-idle-inhibit-manager-v1 inhibitor (prevents idle auto-lock!)
    pub idle_inhibitors: Vec<WlSurface>,
    /// Active cubic ease-out micro-animations per window (respects theme.effects.animation_ms)
    pub window_anims: HashMap<WindowKey, WindowAnim>,
    /// Active workspace-switch slide animation `(started, direction_sign)`
    pub desktop_slide_anim: Option<(Instant, i8)>,

    pub config_path: Option<PathBuf>,
    /// Effective config: `vexel.kdl` plus the matching monitor profile merged into
    /// `outputs` / `output_scales`. Never written back to disk by the WM.
    pub config: VexelConfig,
    /// `outputs {}` / `output_scales` exactly as the user wrote them in `vexel.kdl`.
    pub explicit_outputs: HashMap<String, vexel_protocol::OutputConfig>,
    pub explicit_output_scales: HashMap<String, f32>,
    /// `outputs {}` and `ui { scale }` as last read from the file. Unlike `explicit_outputs`
    /// this never takes in changes made over IPC, so a reload can tell what was edited.
    pub file_outputs: HashMap<String, vexel_protocol::OutputConfig>,
    pub file_ui_scale: Option<f32>,
    /// Auto-learned docked/undocked layouts (`$XDG_STATE_HOME/vexel/output-profiles.json`).
    pub learned_profiles: vexel_protocol::output_profiles::LearnedOutputProfiles,
    pub learned_profiles_path: Option<PathBuf>,
    /// Pending debounced write of the learned profile for the current monitor set.
    pub profile_snapshot_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    /// Output modes in `config.outputs` changed; the DRM backend applies them via modeset.
    pub output_modes_dirty: bool,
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
    /// App icons for titlebars and Alt+Tab (icon-theme lookups cached per name/size).
    pub icon_loader: vexel_ui::IconLoader,
    /// app_id → resolved Freedesktop icon name (desktop-entry lookups happen once per app).
    pub app_icon_names: HashMap<String, Option<String>>,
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
    /// Open `ext-image-copy-capture-v1` sessions (screen sharing).
    pub captures: Vec<CaptureSession>,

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
    /// Start of the idle time auto-suspend counts. Unlike `last_user_activity`, locking the
    /// screen does not restart it.
    pub idle_since: Instant,
    /// Last time ext-idle-notify was told about activity (throttled, see `touch_activity`).
    pub last_idle_notify: Option<Instant>,
    /// Outstanding IPC captures. Limit GPU readback to one frame per output and one
    /// window preview per pass, even when several clients request pictures at once.
    pub pending_screenshots: VecDeque<PendingScreenshot>,
    pub pending_window_thumbs: VecDeque<(u64, PathBuf)>,
    /// Queued VT switch (1..=12) triggered by Ctrl+Alt+F1..F12 on bare-metal DRM/KMS.
    pub pending_vt_switch: Option<i32>,
    /// Active XWayland DISPLAY (e.g. `:0`) managed by `xwayland-satellite` on DRM sessions.
    pub xwayland_display: Option<String>,
    /// The auto-spawned `vexel-shell` process, so `restart_shell` can hot-swap it.
    pub shell: daemons::Daemon,
    /// The auto-spawned `xwayland-satellite` so WM exit/restart leaves zero duplicate daemons.
    pub xwayland: daemons::Daemon,
    /// The auto-spawned `vexel-polkit` so WM exit/restart leaves zero duplicate daemons.
    pub polkit_agent: daemons::Daemon,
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
        register_image_capture_globals(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let cursor_shape_manager_state = CursorShapeManagerState::new::<Self>(&dh);
        let session_lock_state = SessionLockManagerState::new::<Self, _>(&dh, client_is_trusted);
        let idle_inhibit_state = IdleInhibitManagerState::new::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let data_control_state = DataControlState::new::<Self, _>(
            &dh,
            Some(&primary_selection_state),
            client_is_trusted,
        );
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&dh);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, libc::CLOCK_MONOTONIC as u32);
        let xdg_activation_state = XdgActivationState::new::<Self>(&dh);
        let idle_notifier_state = IdleNotifierState::new(&dh, loop_handle.clone());
        let foreign_toplevel_list =
            ForeignToplevelListState::new_with_filter::<Self>(&dh, client_is_trusted);
        let xdg_foreign = XdgForeignState::new::<Self>(&dh);
        TextInputManagerState::new::<Self>(&dh);
        InputMethodManagerState::new::<Self, _>(&dh, client_is_trusted);
        SecurityContextState::new::<Self, _>(&dh, client_is_trusted);
        register_extra_protocols(&dh);
        let desktop_count = config.desktops.clamp(1, 9);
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
                // A unit test must not talk to the shell of a live session.
                if cfg!(test) {
                    return;
                }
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

        let learned_profiles_path = if cfg!(test) {
            None
        } else {
            vexel_protocol::output_profiles::LearnedOutputProfiles::default_path()
        };
        let (night_light_enabled, night_light_temp_k) = learned_profiles_path
            .as_deref()
            .and_then(|p| night_light_memory::load(p, &config))
            .unwrap_or_else(|| night_light_memory::configured(&config));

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
            xdg_activation_state,
            drm_syncobj_state: None,
            idle_notifier_state,
            foreign_toplevel_list,
            xdg_foreign,
            tearing_surfaces: HashSet::new(),
            tearing_control_bound: HashSet::new(),
            toplevel_drags: HashMap::new(),
            active_toplevel_drag: None,
            dnd_icon: None,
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
            shortcut_capture: None,
            pressed_keys: Vec::new(),
            media_key_repeat: None,
            libinput_devices: Vec::new(),
            night_light_enabled,
            night_light_temp_k,
            night_light_dirty: true,
            night_light_method: NightLightMethod::Unsupported,
            vrr_mode,
            vrr_dirty: true,
            last_vrr_active: false,
            dpms_off: false,
            dpms_dirty: false,
            lid_closed: false,
            parked_outputs: Vec::new(),
            blanked_behind_lid: false,
            active_desktop: 1,
            desktop_count,
            snap_split_ratio: HashMap::new(),
            snap_divider_buf: SolidColorBuffer::default(),
            snap_divider_hovered: None,
            session_lock: None,
            lock_respawned_at: None,
            idle_inhibitors: Vec::new(),
            window_anims: HashMap::new(),
            desktop_slide_anim: None,
            config_path,
            explicit_outputs: config.outputs.clone(),
            explicit_output_scales: config.output_scales.clone(),
            file_outputs: config.outputs.clone(),
            file_ui_scale: config.ui_scale,
            learned_profiles: learned_profiles_path
                .as_deref()
                .map(vexel_protocol::output_profiles::LearnedOutputProfiles::load)
                .unwrap_or_default(),
            learned_profiles_path,
            profile_snapshot_timer: None,
            output_modes_dirty: true,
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
            icon_loader: vexel_ui::IconLoader::new(),
            app_icon_names: HashMap::new(),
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
            captures: Vec::new(),
            next_window_id: 1,
            cascade_step: 0,
            window_meta: HashMap::new(),
            damage_generation: 1,
            output_damage_gen: HashMap::new(),
            last_user_activity: Instant::now(),
            idle_since: Instant::now(),
            last_idle_notify: None,
            pending_screenshots: VecDeque::new(),
            pending_window_thumbs: VecDeque::new(),
            pending_vt_switch: None,
            xwayland_display: None,
            shell: Default::default(),
            xwayland: Default::default(),
            polkit_agent: Default::default(),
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
        self.flush_learned_profiles();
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
                self.output_damage_gen
                    .entry(out.name())
                    .or_insert(self.damage_generation);
            }
        }
    }

    /// The surface shown under the pointer during a drag, and where its corner is. `None`
    /// also once its program is gone.
    pub fn dnd_icon_at(&self) -> Option<(&WlSurface, Point<f64, Logical>)> {
        let icon = self.dnd_icon.as_ref().filter(|i| i.surface.alive())?;
        Some((&icon.surface, self.pointer_location + icon.offset.to_f64()))
    }

    /// Repaints the monitors the drag icon is on. It is larger than the pointer and may
    /// reach over to the next one; to be called before and after the pointer moves.
    pub fn mark_dnd_icon_dirty(&mut self) {
        let Some((surface, loc)) = self.dnd_icon_at() else {
            return;
        };
        let icon = smithay::desktop::utils::bbox_from_surface_tree(surface, loc.to_i32_round());
        let touched: Vec<String> = self
            .outputs
            .iter()
            .filter(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.overlaps(icon))
            })
            .map(|o| o.name())
            .collect();
        for name in touched {
            self.mark_output_dirty(&name);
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

    /// `<x> <y> <output>` for a menu the shell opens at `pos`: the shell places its panels
    /// within one output, so the position is relative to that output.
    pub fn shell_menu_anchor(&self, pos: Point<f64, Logical>) -> String {
        let output = self.output_at(pos);
        let origin = output
            .as_ref()
            .and_then(|o| self.space.output_geometry(o))
            .map(|geo| geo.loc)
            .unwrap_or_default();
        let at = pos.to_i32_round::<i32>() - origin;
        let name = output.map(|o| o.name()).unwrap_or_default();
        format!("{} {} {name}", at.x, at.y).trim_end().to_string()
    }

    /// A powered-down monitor may remain connected indefinitely. Never service stale
    /// requests on its first frame when it wakes back up.
    pub fn expire_screenshots(&mut self) {
        self.pending_screenshots.retain(|shot| {
            shot.requested.elapsed() < Duration::from_secs(5) && self.outputs.contains(&shot.output)
        });
    }

    pub fn screenshot_index_for(&self, output: &Output) -> Option<usize> {
        self.pending_screenshots
            .iter()
            .position(|shot| &shot.output == output)
    }

    pub fn take_screenshot_for(&mut self, output: &Output) -> Option<PathBuf> {
        let index = self.screenshot_index_for(output)?;
        self.pending_screenshots.remove(index).map(|shot| shot.path)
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

    /// The output `window` is on or, while a snap or restore still waits for the client to
    /// take its new size, the one it is about to be on.
    pub fn destination_output(&self, window: &Window) -> Option<Output> {
        match self.window_center(window) {
            Some(center) => self.output_at(center),
            None => self.primary_output(),
        }
    }

    /// The middle of `window` where it is, or where it is about to be (see
    /// [`Self::destination_output`]).
    pub(super) fn window_center(&self, window: &Window) -> Option<Point<f64, Logical>> {
        let pending = Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .and_then(|m| m.pending_location);
        let (loc, size) = match pending {
            Some((_, loc, _)) => (
                loc,
                window
                    .toplevel()
                    .and_then(|t| t.with_pending_state(|s| s.size))
                    .unwrap_or_else(|| window.geometry().size),
            ),
            None => (self.space.element_location(window)?, window.geometry().size),
        };
        Some(Point::from((
            loc.x as f64 + (size.w.max(1) as f64) * 0.5,
            loc.y as f64 + (size.h.max(1) as f64) * 0.5,
        )))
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

    /// An output went away (monitor unplugged, connector disconnected). Its layer surfaces
    /// get `closed`, so that panel, wallpaper or launcher clients can put them up again on
    /// an output that is left, and nothing of the compositor keeps pointing at the output
    /// or its surfaces. The caller re-lays out the remaining outputs afterwards.
    pub fn remove_output(&mut self, output: &Output) {
        let name = output.name();

        let mut keep_sc = Vec::with_capacity(self.pending_screencopies.len());
        for req in self.pending_screencopies.drain(..) {
            if req.output_name == name {
                req.frame.failed();
            } else {
                keep_sc.push(req);
            }
        }
        self.pending_screencopies = keep_sc;

        // Unmapping them also gives the exclusive zones back and sends `wl_surface.leave`.
        // The clients still own the (now inert) surfaces and destroy them on `closed`.
        let closed: Vec<WlSurface> = {
            let mut map = layer_map_for_output(output);
            let layers: Vec<_> = map.layers().cloned().collect();
            for layer in &layers {
                map.unmap_layer(layer);
                layer.layer_surface().send_close();
            }
            layers.iter().map(|l| l.wl_surface().clone()).collect()
        };
        for surface in &closed {
            for (popup, _) in PopupManager::popups_for_surface(surface) {
                if let PopupKind::Xdg(popup) = popup {
                    popup.send_popup_done();
                }
            }
        }
        if !closed.is_empty() {
            info!(output = %name, surfaces = closed.len(), "closed the layer surfaces of a removed output");
        }
        let lock_surface = self
            .session_lock
            .as_mut()
            .and_then(|lock| lock.surfaces.remove(&name))
            .map(|s| s.wl_surface().clone());

        self.space.unmap_output(output);
        self.outputs.retain(|o| o != output);
        self.parked_outputs.retain(|(_, o)| o != output);
        self.output_damage_gen.remove(&name);
        if self.snap_preview.as_ref().is_some_and(|(o, _)| *o == name) {
            self.snap_preview = None;
        }
        if self.snap_divider_hovered.as_deref() == Some(name.as_str()) {
            self.snap_divider_hovered = None;
        }

        // The keyboard must not stay on a surface nobody can see any more.
        let focus = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        let focus_root = focus.map(|f| match self.popups.find_popup(&f) {
            Some(popup) => smithay::desktop::find_popup_root_surface(&popup).unwrap_or(f),
            None => f,
        });
        let lost_focus = focus_root
            .is_some_and(|root| closed.contains(&root) || lock_surface.as_ref() == Some(&root));
        if lost_focus {
            if self.is_screen_locked() {
                // Locked: only the lock screen of another output may take over, never
                // a window.
                let other_lock_surface = self
                    .session_lock
                    .as_ref()
                    .and_then(|lock| lock.surfaces.values().next())
                    .map(|s| s.wl_surface().clone())
                    .or_else(|| {
                        self.outputs.iter().find_map(|o| {
                            layer_map_for_output(o)
                                .layers()
                                .find(|l| {
                                    l.layer() == Layer::Overlay && l.namespace() == "vexel-lock"
                                })
                                .map(|l| l.wl_surface().clone())
                        })
                    });
                if let Some(kb) = self.seat.get_keyboard() {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    kb.set_focus(self, other_lock_surface, serial);
                }
            } else {
                self.focus_top_window();
            }
        }
        self.mark_dirty();
    }

    /// Hands the keyboard to the most recently used visible window (none: nobody has it),
    /// after the surface that had it went away.
    pub fn focus_top_window(&mut self) {
        let top = self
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
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(win) = top {
            self.focus_window(&win, serial);
        } else if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, None, serial);
        }
    }

    /// Sends the pointer where it already is, so that its focus follows what is under it
    /// now: after an output change the surface it was on may have moved or be gone.
    pub fn refresh_pointer_focus(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let time = self.start_time.elapsed().as_millis() as u32;
        let location = self.pointer_location;
        let under = self.surface_under(location);
        pointer.motion(
            self,
            under,
            &smithay::input::pointer::MotionEvent {
                location,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    /// For a click or a turn of the wheel without a movement before it: a menu or window may
    /// have opened or closed below the resting pointer, and what is there now gets it.
    pub fn follow_resting_pointer(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if pointer.is_grabbed() {
            return;
        }
        let under = self.surface_under(self.pointer_location).map(|(s, _)| s);
        if pointer.current_focus() != under {
            self.refresh_pointer_focus();
        }
    }

    /// Re-lays out all outputs in global Space coordinates, honoring per-output
    /// `primary`, `x`/`y` coordinates, and `transform` from `vexel.kdl`. The coordinates
    /// say how the monitors stand to each other: where a scale or mode change since then
    /// left a gap or an overlap, the neighbours move up (see [`outputs::close_layout_gaps`]).
    /// Windows and pointer go along with the monitor they are on.
    pub fn relayout_outputs(&mut self) {
        let on_board = self.outputs_with_contents();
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
        let mut layout = Vec::with_capacity(outputs.len());
        for out in &outputs {
            let ocfg = self.config.outputs.get(&out.name()).cloned();
            let tr = match ocfg.as_ref().map(|c| c.transform) {
                Some(vexel_protocol::OutputTransform::Normal) => {
                    Some(smithay::utils::Transform::Normal)
                }
                Some(vexel_protocol::OutputTransform::Rotate90) => {
                    Some(smithay::utils::Transform::_90)
                }
                Some(vexel_protocol::OutputTransform::Rotate180) => {
                    Some(smithay::utils::Transform::_180)
                }
                Some(vexel_protocol::OutputTransform::Rotate270) => {
                    Some(smithay::utils::Transform::_270)
                }
                // Nothing configured (any more): undo a rotation, but leave the flipped
                // output of the nested backend alone.
                None => matches!(
                    out.current_transform(),
                    smithay::utils::Transform::_90
                        | smithay::utils::Transform::_180
                        | smithay::utils::Transform::_270
                )
                .then_some(smithay::utils::Transform::Normal),
            };
            if let Some(tr) = tr.filter(|tr| *tr != out.current_transform()) {
                out.change_current_state(None, Some(tr), None, None);
            }
            let pos = match ocfg.and_then(|c| c.x.zip(c.y)) {
                Some((cx, cy)) => (cx, cy),
                None => (cursor_x, 0),
            };
            self.space.map_output(out, pos);
            let geo = self.output_geometry_or_default(Some(out));
            cursor_x = cursor_x.max(pos.0 + geo.size.w);
            layout.push(geo);
        }
        outputs::close_layout_gaps(&mut layout);

        for (out, geo) in outputs.iter().zip(layout) {
            self.space.map_output(out, geo.loc);
            let mut map = layer_map_for_output(out);
            map.arrange();
            for layer in map.layers() {
                layer.layer_surface().send_pending_configure();
            }
        }
        self.carry_contents_along(on_board);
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
        {
            // The guard must be dropped before `relayout_outputs`, which locks the same
            // per-output layer map again (std Mutex: self-deadlock, the whole WM froze).
            let mut map = layer_map_for_output(&output);
            map.arrange();
            for layer in map.layers() {
                Self::set_surface_tree_preferred_scale(layer.wl_surface(), scale_f64);
                layer.layer_surface().send_pending_configure();
            }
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
        if !self.outputs.iter().any(|o| o.name() == name) {
            return false;
        }
        if x.is_some() || y.is_some() || primary == Some(true) {
            self.hold_output_positions();
        }
        // Settings sends explicit user choices: they are both explicit config (what
        // vexel-settings writes to vexel.kdl) and part of the effective config.
        for outputs in [&mut self.explicit_outputs, &mut self.config.outputs] {
            if primary == Some(true) {
                for ocfg in outputs.values_mut() {
                    ocfg.primary = false;
                }
            }
            let entry = outputs.entry(name.to_string()).or_default();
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
                entry.mode = Some(match refresh_mhz {
                    Some(hz) => vexel_protocol::output_profiles::format_output_mode(w, h, hz),
                    None => format!("{w}x{h}"),
                });
            }
        }
        if width.is_some() && height.is_some() {
            // The DRM backend performs the real modeset on its next iteration.
            self.output_modes_dirty = true;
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

    /// Compute `(full_fingerprint, connector_only_fingerprint)` for currently connected monitors.
    pub fn active_output_profile_keys(&self) -> (String, String) {
        let pairs: Vec<(String, String)> = self
            .outputs
            .iter()
            .map(|o| (o.name(), o.physical_properties().model))
            .collect();
        let names: Vec<String> = pairs.iter().map(|(n, _)| n.clone()).collect();
        (
            vexel_protocol::output_profile_key(&pairs),
            vexel_protocol::output_profile_key_connectors(&names),
        )
    }

    /// Rebuild the effective `config.outputs` / `config.output_scales` from the explicit
    /// `vexel.kdl` values plus the profile matching the connected monitors: a profile
    /// written in `vexel.kdl` (`output-profile`) first, else an auto-learned one.
    /// Explicit fields always win. Returns the applied profile key, if any.
    pub fn merge_output_profile_into_config(&mut self) -> Option<String> {
        self.config.outputs = self.explicit_outputs.clone();
        self.config.output_scales = self.explicit_output_scales.clone();
        if self.outputs.is_empty() {
            return None;
        }
        let (full_key, conn_key) = self.active_output_profile_keys();
        let profile = self
            .config
            .output_profiles
            .get(&full_key)
            .or_else(|| self.config.output_profiles.get(&conn_key))
            .or_else(|| self.learned_profiles.lookup(&full_key, &conn_key))?
            .clone();
        let key = full_key;
        let explicit_primary = self.explicit_outputs.values().any(|o| o.primary);
        for out in &self.outputs {
            let name = out.name();
            let learned = profile.get(&name);
            let mut merged = vexel_protocol::output_profiles::merge_output_config(
                self.explicit_outputs.get(&name),
                learned,
            );
            if !explicit_primary {
                merged.primary = learned.is_some_and(|l| l.primary);
            }
            if let Some(scale) = merged.scale {
                self.config
                    .output_scales
                    .entry(name.clone())
                    .or_insert(scale.clamp(0.5, 3.0));
            }
            if merged != vexel_protocol::OutputConfig::default() {
                self.config.outputs.insert(name, merged);
            }
        }
        Some(key)
    }

    /// Monitors that do not have the scale the effective config says, with that scale.
    pub(crate) fn differing_output_scales(&self) -> Vec<(String, f32)> {
        self.outputs
            .iter()
            .filter_map(|o| {
                let want = self.config.output_scales.get(&o.name())?.clamp(0.5, 3.0);
                let cur = o.current_scale().fractional_scale() as f32;
                ((want - cur).abs() > 1e-3).then(|| (o.name(), want))
            })
            .collect()
    }

    /// Hotplug: apply the matching monitor profile (scales, positions, transforms,
    /// primary, modes). Returns `true` if a profile matched and the layout was applied.
    pub fn apply_matching_output_profile(&mut self) -> bool {
        let applied = self.merge_output_profile_into_config();
        self.output_modes_dirty = true;
        let Some(key) = applied else {
            return false;
        };
        info!(profile = %key, "restoring matching monitor profile");
        for (name, scale) in self.differing_output_scales() {
            self.apply_single_output_scale(&name, scale);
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

    /// Whether something the user can see (a video, a presentation) keeps the session from
    /// going idle. A minimized window, one on another desktop or anything behind the lock
    /// screen does not. Tells ext-idle-notify as well: nobody announces that a surface with
    /// an inhibitor died with its client or is out of sight.
    pub fn has_active_idle_inhibitor(&mut self) -> bool {
        self.idle_inhibitors.retain(|s| s.alive());
        let inhibited = !self.idle_inhibitors.is_empty()
            && !self.is_screen_locked()
            && self
                .idle_inhibitors
                .iter()
                .any(|s| self.surface_is_visible(s));
        self.idle_notifier_state.set_is_inhibited(inhibited);
        inhibited
    }

    /// The window `surface` belongs to is visible, or its panel or overlay is up.
    fn surface_is_visible(&self, surface: &WlSurface) -> bool {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        self.space.elements().any(|w| {
            w.toplevel().is_some_and(|t| t.wl_surface() == &root) && self.window_is_visible(w)
        }) || self.outputs.iter().any(|o| {
            layer_map_for_output(o)
                .layers()
                .any(|l| l.wl_surface() == &root)
        })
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

    /// The window surface `surface` belongs to: up from subsurfaces, and from a menu to the
    /// window that opened it. Another root surface (a panel) is returned as it is.
    pub fn toplevel_root(&self, surface: &WlSurface) -> WlSurface {
        let top = |surface: &WlSurface| {
            let mut root = surface.clone();
            while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                root = parent;
            }
            root
        };
        let root = top(surface);
        self.popups
            .find_popup(&root)
            .and_then(|popup| smithay::desktop::find_popup_root_surface(&popup).ok())
            .map_or(root, |owner| top(&owner))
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

    /// The window floats from now on with the size it has (it is resized or dragged). The
    /// client is told that it is no longer maximized or fullscreen.
    pub fn clear_window_snap(&mut self, window: &Window) {
        let Some(meta) = Self::window_key(window).and_then(|k| self.window_meta.get_mut(&k)) else {
            return;
        };
        if meta.snap.take().is_none() {
            return;
        }
        // The floating geometry from before belongs to the state that ends here.
        meta.saved_geometry = None;
        meta.fullscreen_saved_snap = None;
        if let Some(prev_ssd) = meta.fullscreen_saved_ssd.take() {
            meta.ssd = prev_ssd;
        }
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::Fullscreen);
            });
            toplevel.send_pending_configure();
        }
    }

    /// The window is moved otherwise: a resize the client is still busy with no longer
    /// decides where it goes.
    pub fn forget_resize_anchor(&mut self, window: &Window) {
        if let Some(meta) = Self::window_key(window).and_then(|k| self.window_meta.get_mut(&k)) {
            meta.resize_anchor = None;
        }
    }

    pub fn set_window_ssd(&mut self, surface: &ToplevelSurface, ssd: bool) {
        let key = Self::surface_key(surface.wl_surface());
        if let Some(meta) = self.window_meta.get_mut(&key) {
            meta.ssd = ssd;
        }
    }

    /// The themed app icon for `app_id`, rasterized at `px` physical pixels, or `None` when
    /// the icon theme has nothing for it (callers fall back to the two-letter badge).
    pub fn app_icon(&mut self, app_id: &str, px: u32) -> Option<vexel_ui::IconPixmap> {
        let key = app_id.trim().to_ascii_lowercase();
        if key.is_empty() || px == 0 {
            return None;
        }
        let name = self
            .app_icon_names
            .entry(key)
            .or_insert_with(|| vexel_ui::app_icon_name(app_id))
            .clone()?;
        let appearance = self.theme.meta.appearance;
        self.icon_loader
            .set_preferred_theme(Some(self.theme.effective_icon_theme(appearance)));
        let is_dark = appearance == vexel_protocol::theme::Appearance::Dark;
        let tint =
            vexel_ui::Color::from_hex_or(&self.theme.colors.text_primary, vexel_ui::Color::WHITE);
        self.icon_loader.load(&name, None, is_dark, false, px, tint)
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
            // The Top layer (taskbar) is not drawn on an output that shows a fullscreen
            // window, so it must not take the pointer there either: the bottom strip of
            // a fullscreen video or game belongs to that window.
            let top_hidden =
                layers.contains(&Layer::Top) && self.output_has_fullscreen_window(out_geo);
            let map = layer_map_for_output(output);
            for &layer_kind in layers {
                if top_hidden && layer_kind == Layer::Top {
                    continue;
                }
                for layer in map.layers_on(layer_kind).rev() {
                    if let Some(geo) = map.layer_geometry(layer) {
                        if geo.to_f64().contains(local_pos) {
                            if let Some((surface, loc)) = layer
                                .surface_under(local_pos - geo.loc.to_f64(), WindowSurfaceType::ALL)
                            {
                                return Some((surface, (loc + geo.loc + out_geo.loc).to_f64()));
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// A visible fullscreen window covers (part of) the output at `out_geo`. Rendering hides
    /// that output's Top layer then (see `collect_output_elements`), and so does hit-testing.
    pub fn output_has_fullscreen_window(&self, out_geo: Rectangle<i32, Logical>) -> bool {
        self.space.elements().any(|w| {
            self.window_is_fullscreen(w)
                && self.window_is_visible(w)
                && self
                    .space
                    .element_location(w)
                    .is_some_and(|loc| out_geo.overlaps(Rectangle::new(loc, w.geometry().size)))
        })
    }

    pub fn layer_wants_keyboard(&self, surface: &WlSurface) -> bool {
        for output in &self.outputs {
            let map = layer_map_for_output(output);
            let found = map.layers().find(|l| l.wl_surface() == surface).map(|l| {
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
            if win
                .toplevel()
                .map(|t| t.wl_surface() == &root)
                .unwrap_or(false)
            {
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
        let Some(root) =
            smithay::desktop::find_popup_root_surface(&PopupKind::Xdg(popup.clone())).ok()
        else {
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
    /// - Multi-display (docked clamshell): keep session active on external displays and take
    ///   the internal `eDP-*` panel out of the desktop until the lid is opened again.
    pub fn handle_lid_switch(&mut self, closed: bool) {
        self.lid_closed = closed;
        self.dpms_dirty = true;
        if closed {
            if self.sync_lid_outputs() {
                info!("laptop lid closed while docked — entering clamshell mode");
                self.outputs_changed();
            } else if self
                .outputs
                .iter()
                .all(|o| Self::is_internal_output(&o.name()))
            {
                info!("laptop lid closed (single display) — locking session and blanking display");
                if !self.is_screen_locked() && !self.is_greeter_mode() {
                    self.spawn_command("vexel-lock");
                }
                self.dpms_off = true;
            }
        } else {
            info!("laptop lid opened — waking display(s)");
            self.dpms_off = false;
            self.blanked_behind_lid = false;
            self.last_user_activity = Instant::now();
            self.idle_since = Instant::now();
            if self.sync_lid_outputs() {
                self.outputs_changed();
            }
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
            let target_out = self
                .output_for_window(&win)
                .unwrap_or_else(|| primary.clone());
            // Fullscreen and snapped windows keep their state and follow the new output
            // geometry. (`snap_window_on_output` would toggle a maximized window back to
            // floating and throw a fullscreen one out of fullscreen.)
            if self.window_is_fullscreen(&win) {
                self.refit_fullscreen_window(&win, &target_out);
                self.sync_window_preferred_scale(&win, &target_out);
                continue;
            }
            if let Some(zone) = self.window_snap(&win) {
                self.apply_snap(&win, Some(&target_out), zone, false);
                self.sync_window_preferred_scale(&win, &target_out);
                continue;
            }
            let Some(loc) = self.space.element_location(&win) else {
                continue;
            };
            // Floating: the title bar stays reachable, and a window that is now larger
            // than the work area (smaller mode, higher scale, smaller remaining output)
            // is shrunk to it.
            let size = win.geometry().size;
            let fitted = self.fit_floating_window(
                &win,
                Some(&target_out),
                Rectangle::new(loc, size),
                Placement::Reachable,
            );
            if fitted.size != size {
                Self::request_floating_size(&win, fitted.size);
            }
            if fitted.loc != loc {
                self.relocate_window(&win, fitted.loc);
            }
            self.sync_window_preferred_scale(&win, &target_out);
        }
        self.notify_shell("windows_changed");
    }

    /// A panel appeared, went away or changed size. Keep previously visible windows
    /// clear of the panel, including apps that started before the shell.
    pub fn refit_windows_for_work_area(
        &mut self,
        output: &Output,
        previous_zone: Rectangle<i32, Logical>,
    ) {
        let geometry = self.output_geometry_or_default(Some(output));
        let previous = if previous_zone.is_empty() {
            geometry
        } else {
            Rectangle::new(geometry.loc + previous_zone.loc, previous_zone.size)
        };
        let area = self.usable_work_area_for(Some(output));
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        for win in windows {
            if self.window_is_fullscreen(&win) {
                continue;
            }
            if let Some(zone) = self.window_snap(&win) {
                if self.destination_output(&win).as_ref() == Some(output) {
                    self.apply_snap(&win, Some(output), zone, false);
                }
                continue;
            }
            if !area.contains_rect(previous) {
                self.refit_visible_floating_window(&win, previous, area);
            }
        }
    }

    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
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
        // A window attached to an xdg-toplevel-drag sits under the cursor; skip it so
        // drop targets below it receive the DnD motion/drop.
        let dragged = self.dragged_toplevel_key();
        for window in self.space.elements().rev() {
            if !self.window_is_visible(window) {
                continue;
            }
            if dragged.is_some() && Self::window_key(window).as_ref() == dragged {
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
                        let layout = crate::decorations::compute_titlebar_layout(
                            location,
                            geo.size,
                            &self.theme,
                        );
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
        let dir = if target > self.active_desktop {
            1i8
        } else {
            -1i8
        };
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
            self.clear_keyboard_focus(serial);
            self.refresh_toplevel_activation();
            self.notify_shell("windows_changed");
        }
        self.notify_shell(&format!(
            "osd desktop {}/{}",
            self.active_desktop, self.desktop_count
        ));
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
            } else {
                self.clear_keyboard_focus(serial);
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

    /// The monitor `delta` steps to the right (negative: left) of the one `window` is on,
    /// going round at the ends. `None` if that is the same one.
    fn neighbour_output(&self, window: &Window, delta: i8) -> Option<Output> {
        // `outputs` starts with the primary monitor, wherever that one stands.
        let mut row = self.outputs.clone();
        row.sort_by_key(|o| {
            let loc = self.output_geometry_or_default(Some(o)).loc;
            (loc.x, loc.y)
        });
        let cur_out = self.destination_output(window)?;
        let cur_idx = row.iter().position(|o| *o == cur_out)?;
        let next_idx = (cur_idx as i32 + delta as i32).rem_euclid(row.len() as i32) as usize;
        (next_idx != cur_idx).then(|| row.swap_remove(next_idx))
    }

    pub fn move_window_to_monitor(&mut self, window: &Window, delta: i8) {
        let Some(target_out) = self.neighbour_output(window, delta) else {
            return;
        };
        let cur_out = self.destination_output(window);
        self.sync_window_preferred_scale(window, &target_out);
        if self.window_is_fullscreen(window) {
            self.raise_window(window);
            self.refit_fullscreen_window(window, &target_out);
        } else if let Some(zone) = self.window_snap(window) {
            // Not `snap_window_on_output`: that would restore a maximized window.
            self.raise_window(window);
            self.apply_snap(window, Some(&target_out), zone, false);
        } else {
            let old_area = self.usable_work_area_for(cur_out.as_ref());
            let new_area = self.usable_work_area_for(Some(&target_out));
            let loc = self.space.element_location(window).unwrap_or(old_area.loc);
            let tb_h = self.window_frame(window).titlebar;
            let rel_x = (loc.x - old_area.loc.x).max(0);
            let rel_y = (loc.y - old_area.loc.y).max(tb_h);
            let size = window.geometry().size;
            // The same spot on the other monitor; shrunk if that one is smaller.
            let wanted = Rectangle::new(
                Point::from((new_area.loc.x + rel_x, new_area.loc.y + rel_y)),
                size,
            );
            let fitted =
                self.fit_floating_window(window, Some(&target_out), wanted, Placement::Reachable);
            if fitted.size != size {
                Self::request_floating_size(window, fitted.size);
            }
            self.forget_resize_anchor(window);
            self.space.map_element(window.clone(), fitted.loc, true);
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
                let out = self.destination_output(window);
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
                    // Remembered on a larger output or at a lower scale, maybe.
                    let restore = self.fit_floating_window(
                        window,
                        out.as_ref(),
                        restore,
                        Placement::Reachable,
                    );
                    self.raise_window(window);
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
            (Some(SnapZone::Left), SnapZone::Left) => {
                self.snap_onto_neighbour(window, -1, SnapZone::Right);
            }
            (Some(SnapZone::Right), SnapZone::Right) => {
                self.snap_onto_neighbour(window, 1, SnapZone::Left);
            }
            _ => {
                self.snap_window(window, requested);
            }
        }
    }

    /// Already at the edge of its monitor: over to the near half of the next one.
    fn snap_onto_neighbour(&mut self, window: &Window, delta: i8, zone: SnapZone) {
        if let Some(target_out) = self.neighbour_output(window, delta) {
            self.sync_window_preferred_scale(window, &target_out);
            self.snap_window_on_output(window, Some(&target_out), zone);
        }
    }

    pub fn set_window_fullscreen(
        &mut self,
        window: &Window,
        output: Option<&Output>,
        fullscreen: bool,
    ) {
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
                meta.fullscreen_saved_snap = meta.snap;
                meta.ssd = false;
                meta.snap = Some(SnapZone::Maximize);
            }
            self.raise_window(window);
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(out_geo.size);
            });
            let serial = toplevel.send_configure();
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.pending_location = Some((serial, out_geo.loc, Instant::now()));
            }
        } else {
            // Clients send `unset_fullscreen` for windows that are not fullscreen as well
            // (toolkits do it when they apply their initial window state): that must not
            // unsnap the window or resize it to the fallback geometry.
            if !self.window_is_fullscreen(window) {
                toplevel.send_pending_configure();
                return;
            }
            let (restore, prev_snap) = match self.window_meta.get_mut(&key) {
                Some(meta) => {
                    if let Some(prev_ssd) = meta.fullscreen_saved_ssd.take() {
                        meta.ssd = prev_ssd;
                    }
                    meta.snap = None;
                    let prev_snap = meta.fullscreen_saved_snap.take();
                    let restore = if prev_snap.is_some() {
                        // Still needed: the floating geometry behind the snap zone.
                        None
                    } else {
                        meta.saved_geometry.take()
                    };
                    (restore, prev_snap)
                }
                None => (None, None),
            };
            self.raise_window(window);
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
            });
            if let Some(zone) = prev_snap {
                // Back into the zone it left for fullscreen (maximized stays maximized).
                self.apply_snap_keep_saved(window, out.as_ref(), zone);
                return;
            }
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
            // Remembered on a larger output or at a lower scale, maybe.
            let restore =
                self.fit_floating_window(window, out.as_ref(), restore, Placement::Reachable);
            toplevel.with_pending_state(|state| {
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

    /// A fullscreen window's output changed size or went away: keep it fullscreen and make
    /// it cover `output`.
    fn refit_fullscreen_window(&mut self, window: &Window, output: &Output) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let key = Self::surface_key(toplevel.wl_surface());
        let out_geo = self.output_geometry_or_default(Some(output));
        toplevel.with_pending_state(|state| {
            state.size = Some(out_geo.size);
        });
        if window.geometry().size != out_geo.size {
            let serial = toplevel.send_configure();
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.pending_location = Some((serial, out_geo.loc, Instant::now()));
            }
        } else {
            toplevel.send_pending_configure();
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.pending_location = None;
            }
            if self.space.element_location(window) != Some(out_geo.loc) {
                self.relocate_window(window, out_geo.loc);
            }
        }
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
    pub fn snap_group_on_output(&self, output: &Output) -> Option<(i32, i32, i32, Window, Window)> {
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
                                crate::decorations::compute_titlebar_layout(
                                    loc,
                                    geo.size,
                                    &self.theme,
                                )
                                .outer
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
        self.snap_split_ratio
            .insert(output_name.to_string(), clamped);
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
        self.raise_transient_children(window, 0);
        if let Some(toplevel) = window.toplevel() {
            if let Some(kb) = self.seat.get_keyboard() {
                kb.set_focus(self, Some(toplevel.wl_surface().clone()), serial);
            }
        }
        self.refresh_toplevel_activation();
        self.notify_shell("windows_changed");
    }

    /// Drops the keyboard focus because no window is left to take it. While the screen is
    /// locked the lock surface keeps the keyboard: window management that still runs
    /// underneath (a client minimizing itself, IPC) must never take it away.
    pub fn clear_keyboard_focus(&mut self, serial: Serial) {
        if self.is_screen_locked() {
            return;
        }
        if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, None, serial);
        }
    }

    /// Whether the keyboard focus is unaffected by `closed` going away: it sits on a layer
    /// surface (launcher, start menu) or on another visible window (or one of its popups).
    pub fn focus_survives_closing(&self, closed: &WlSurface) -> bool {
        let Some(focus) = self.seat.get_keyboard().and_then(|kb| kb.current_focus()) else {
            return false;
        };
        if !focus.alive() || &focus == closed {
            return false;
        }
        let root = match self.popups.find_popup(&focus) {
            Some(popup) => match smithay::desktop::find_popup_root_surface(&popup) {
                Ok(root) => root,
                Err(_) => return false,
            },
            None => focus,
        };
        if &root == closed {
            return false;
        }
        self.space.elements().any(|w| {
            self.window_is_visible(w) && w.toplevel().is_some_and(|t| t.wl_surface() == &root)
        }) || self.outputs.iter().any(|o| {
            layer_map_for_output(o)
                .layers()
                .any(|l| l.wl_surface() == &root)
        })
    }

    /// Moves a window without touching the stacking order or the activation state.
    /// (`Space::map_element` always re-inserts the element on top of the stack, so a
    /// background window that is merely re-laid out would jump above the focused one.)
    pub fn relocate_window(&mut self, window: &Window, loc: Point<i32, Logical>) {
        self.forget_resize_anchor(window);
        let above: Vec<Window> = self
            .space
            .elements()
            .skip_while(|w| *w != window)
            .skip(1)
            .cloned()
            .collect();
        self.space.map_element(window.clone(), loc, false);
        for w in &above {
            self.space.raise_element(w, false);
        }
        // Also where it is now: a commit only marks the monitors the window was on before.
        self.mark_dirty();
    }

    /// Brings a window to the front (with its dialogs) without changing the focus.
    pub fn raise_window(&mut self, window: &Window) {
        self.space.raise_element(window, false);
        self.raise_transient_children(window, 0);
    }

    /// Keeps dialogs (`xdg_toplevel.set_parent`, also via xdg-foreign) above
    /// the window they belong to when that window is raised.
    pub fn raise_transient_children(&mut self, parent: &Window, depth: u8) {
        let Some(pwl) = parent.toplevel().map(|t| t.wl_surface().clone()) else {
            return;
        };
        if depth > 8 {
            return;
        }
        let children: Vec<Window> = self
            .space
            .elements()
            .filter(|w| w.toplevel().and_then(|t| t.parent()).as_ref() == Some(&pwl))
            .cloned()
            .collect();
        for child in children {
            self.space.raise_element(&child, false);
            self.raise_transient_children(&child, depth + 1);
        }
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
        infos.sort_by_key(|w| mru.iter().position(|&id| id == w.id).unwrap_or(usize::MAX));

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
        let left_w = ((w as f32) * ratio)
            .round()
            .clamp(160.0, (w - 160).max(160) as f32) as i32;
        let right_w = (w - left_w).max(160);
        match zone {
            SnapZone::Left => Rectangle::new((x, y).into(), (left_w, h).into()),
            SnapZone::Right => Rectangle::new((x + left_w, y).into(), (right_w, h).into()),
            SnapZone::Maximize => Rectangle::new((x, y).into(), (w, h).into()),
            SnapZone::TopLeft => Rectangle::new((x, y).into(), (left_w, h / 2).into()),
            SnapZone::TopRight => Rectangle::new((x + left_w, y).into(), (right_w, h / 2).into()),
            SnapZone::BottomLeft => {
                Rectangle::new((x, y + h / 2).into(), (left_w, h - h / 2).into())
            }
            SnapZone::BottomRight => {
                Rectangle::new((x + left_w, y + h / 2).into(), (right_w, h - h / 2).into())
            }
        }
    }

    pub fn snap_window(&mut self, window: &Window, zone: SnapZone) {
        let out = self.destination_output(window);
        self.snap_window_on_output(window, out.as_ref(), zone);
    }

    /// Snaps a window into `zone` on `output` and brings it to the front. Snapping an
    /// already maximized window to `Maximize` again restores it (toggle).
    pub fn snap_window_on_output(
        &mut self,
        window: &Window,
        output: Option<&Output>,
        zone: SnapZone,
    ) {
        self.raise_window(window);
        if let Some(meta) = Self::window_key(window).and_then(|k| self.window_meta.get_mut(&k)) {
            meta.minimized = false;
        }
        self.apply_snap(window, output, zone, true);
    }

    /// Puts a window that just left fullscreen back into the zone it had before. The saved
    /// floating geometry belongs to that zone and is kept.
    fn apply_snap_keep_saved(&mut self, window: &Window, output: Option<&Output>, zone: SnapZone) {
        let saved = Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .and_then(|m| m.saved_geometry);
        self.apply_snap(window, output, zone, false);
        if let Some(meta) = Self::window_key(window).and_then(|k| self.window_meta.get_mut(&k)) {
            meta.saved_geometry = saved.or(meta.saved_geometry);
        }
    }

    /// Gives a window the geometry of `zone` on `output`. With `toggle_maximize` a window
    /// that is already maximized is restored instead; without it the zone is only
    /// (re-)applied, which is what re-layouts after an output change need. Never changes
    /// the stacking order, and a minimized window stays minimized.
    fn apply_snap(
        &mut self,
        window: &Window,
        output: Option<&Output>,
        zone: SnapZone,
        toggle_maximize: bool,
    ) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let key = Self::surface_key(toplevel.wl_surface());
        // Exit fullscreen cleanly before snapping so SSD and fullscreen state never desync.
        let was_fullscreen = self.window_is_fullscreen(window);
        if was_fullscreen {
            if let Some(meta) = self.window_meta.get_mut(&key) {
                if let Some(prev_ssd) = meta.fullscreen_saved_ssd.take() {
                    meta.ssd = prev_ssd;
                }
                meta.fullscreen_saved_snap = None;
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
        let frame = self.window_frame(window);
        let min_size = Self::window_min_fit_size(window);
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
                fullscreen_saved_snap: None,
                pending_location: None,
                last_acked_serial: None,
                resize_anchor: None,
                hidden_by_show_desktop: false,
                foreign_handle: None,
                last_foreign_title: String::new(),
                last_foreign_app_id: String::new(),
            }
        });

        let current_size = window.geometry().size;

        // The floating geometry to return to. A window coming out of fullscreen still
        // carries the one saved when it went fullscreen (its current size is the output's).
        if meta.snap.is_none() && !(was_fullscreen && meta.saved_geometry.is_some()) {
            if let Some(loc) = self.space.element_location(window) {
                meta.saved_geometry = Some(Rectangle::new(loc, current_size));
            }
        }

        let restore =
            toggle_maximize && zone == SnapZone::Maximize && meta.snap == Some(SnapZone::Maximize);
        let (new_loc, new_size) = if restore {
            let rect = meta.saved_geometry.take().unwrap_or_else(|| {
                Rectangle::new(
                    (area.loc.x + 80, area.loc.y + tb_h + 48).into(),
                    ((area.size.w * 2) / 3, (area.size.h * 2) / 3).into(),
                )
            });
            meta.snap = None;
            // Remembered on a larger output or at a lower scale, maybe.
            let rect = fit_floating_rect(area, rect, frame, min_size, Placement::Reachable);
            (rect.loc, rect.size)
        } else {
            meta.snap = Some(zone);
            (target_loc, target_size)
        };
        let maximized = !restore && zone == SnapZone::Maximize;
        toplevel.with_pending_state(|state| {
            if maximized {
                state.states.set(xdg_toplevel::State::Maximized);
            } else {
                state.states.unset(xdg_toplevel::State::Maximized);
            }
            state.size = Some(new_size);
        });
        let serial = toplevel.send_configure();
        // A size change moves the window on the commit that acks it (no jump in between).
        let move_now = current_size == new_size;
        meta.pending_location = if move_now {
            None
        } else {
            Some((serial, new_loc, Instant::now()))
        };
        if move_now {
            self.relocate_window(window, new_loc);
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
                meta.fullscreen_saved_snap = None;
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
            meta.resize_anchor = None;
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
            // Never larger than the work area it is dragged on; the pointer places it.
            let restore_size = self
                .fit_floating_window(
                    window,
                    out.as_ref(),
                    Rectangle::new(old_loc, restore_size),
                    Placement::Reachable,
                )
                .size;

            let ratio_x = if old_size.w > 0 {
                ((pointer_loc.x - old_loc.x as f64) / old_size.w as f64).clamp(0.05, 0.95)
            } else {
                0.5
            };
            let grab_off_x = (restore_size.w as f64 * ratio_x)
                .round()
                .clamp(24.0, (restore_size.w - 24).max(24) as f64)
                as i32;
            let new_x = (pointer_loc.x.round() as i32 - grab_off_x).clamp(
                area.loc.x - restore_size.w + 80,
                area.loc.x + area.size.w - 80,
            );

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
                meta.hidden_by_show_desktop = false;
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
        } else {
            self.clear_keyboard_focus(serial);
            self.refresh_toplevel_activation();
            self.notify_shell("windows_changed");
        }
    }

    /// Hides all windows of the desktop, or brings back the ones hidden that way. What the
    /// user minimized by hand stays minimized.
    pub fn show_desktop_toggle(&mut self) {
        let active = self.active_desktop;
        let any_visible = self.space.elements().any(|w| self.window_is_visible(w));
        if any_visible {
            for meta in self.window_meta.values_mut() {
                if meta.sticky || meta.desktop == active {
                    meta.hidden_by_show_desktop = !meta.minimized;
                    meta.minimized = true;
                }
            }
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.clear_keyboard_focus(serial);
            self.refresh_toplevel_activation();
            self.notify_shell("windows_changed");
        } else {
            for meta in self.window_meta.values_mut() {
                if (meta.sticky || meta.desktop == active)
                    && std::mem::take(&mut meta.hidden_by_show_desktop)
                {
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

    pub fn register_new_window(&mut self, surface: ToplevelSurface) {
        let key = Self::surface_key(surface.wl_surface());
        let id = self.next_window_id;
        self.next_window_id += 1;

        let (init_title, init_app_id) = with_states(surface.wl_surface(), |states| {
            let d = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|m| m.lock().unwrap());
            let title = d.as_ref().and_then(|s| s.title.clone()).unwrap_or_default();
            let app_id = d
                .as_ref()
                .and_then(|s| s.app_id.clone())
                .unwrap_or_default();
            (title, app_id)
        });
        let foreign_handle = self
            .foreign_toplevel_list
            .new_toplevel::<Self>(&init_title, &init_app_id);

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
                fullscreen_saved_snap: None,
                pending_location: None,
                last_acked_serial: None,
                resize_anchor: None,
                hidden_by_show_desktop: false,
                foreign_handle: Some(foreign_handle),
                last_foreign_title: init_title,
                last_foreign_app_id: init_app_id,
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
        // Tell the client how much room there is (xdg_toplevel.configure_bounds) before it
        // picks its first size, so that well-behaved ones never map larger than the work
        // area. Whether it gets a title bar from us is not known yet: assume it does.
        // Clients that ignore the hint are still fitted on their first commit.
        let bounds = Size::from(((area.size.w - 2).max(1), (area.size.h - tb_h - 2).max(1)));
        surface.with_pending_state(|state| state.bounds = Some(bounds));
        let window = Window::new_wayland_window(surface);
        let col_stride = (area.size.w / 3).clamp(240, 480);
        let max_cols = if area.size.w >= 1400 { 2 } else { 1 };
        let max_x_off = (area.size.w - 720).max(0);
        let max_y_off = (area.size.h - tb_h - 460).max(0);
        let slot_loc = |step: i32| -> Point<i32, Logical> {
            let step_in_col = step % 6;
            let col = (step / 6) % max_cols;
            let x_off = (col * col_stride + step_in_col * 34).min(max_x_off);
            let y_off = (step_in_col * 34).min(max_y_off);
            Point::from((area.loc.x + 48 + x_off, area.loc.y + tb_h + 36 + y_off))
        };
        // Take the first cascade slot no visible window sits on, so closing
        // windows frees their slots again (a plain counter kept walking into
        // the second column and pinned new windows to the right edge).
        let occupied: Vec<Point<i32, Logical>> = self
            .space
            .elements()
            .filter(|w| self.window_is_visible(w))
            .filter_map(|w| self.space.element_location(w))
            .collect();
        let slots = 6 * max_cols;
        let free = (0..slots).find(|&s| {
            let p = slot_loc(s);
            !occupied
                .iter()
                .any(|o| (o.x - p.x).abs() < 17 && (o.y - p.y).abs() < 17)
        });
        let step = free.unwrap_or(self.cascade_step);
        self.cascade_step = step + 1;
        let loc = slot_loc(step);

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

        let target_out = self
            .output_for_window(window)
            .or_else(|| self.active_output());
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
                let w = rule
                    .width
                    .unwrap_or(geo.w.max(640))
                    .clamp(160, area.size.w.max(320));
                let h = rule
                    .height
                    .unwrap_or(geo.h.max(420))
                    .clamp(120, area.size.h.max(240));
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
                    self.space
                        .map_element(window.clone(), Point::from((cx, cy)), true);
                }
            }
            if let Some(zone) = rule.snap {
                if rule.floating != Some(true) {
                    // Not a toggle: a program may have asked to be maximized itself.
                    self.raise_window(window);
                    self.apply_snap(window, target_out.as_ref(), zone, false);
                }
            }
        }
        self.notify_shell("windows_changed");
    }

    /// Push title / app_id changes to ext-foreign-toplevel-list clients. Driven by the
    /// xdg_toplevel set_title / set_app_id hooks instead of every surface commit.
    pub fn sync_foreign_toplevel_metadata(&mut self, surface: &WlSurface) {
        let Some(window) = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == surface)
                    .unwrap_or(false)
            })
            .cloned()
        else {
            return;
        };
        let key = Self::surface_key(surface);
        let (cur_title, cur_app_id) = Self::window_title_and_app_id(&window);
        if let Some(meta) = self.window_meta.get_mut(&key) {
            let mut changed = false;
            if meta.last_foreign_title != cur_title {
                meta.last_foreign_title = cur_title.clone();
                if let Some(ref handle) = meta.foreign_handle {
                    handle.send_title(&cur_title);
                }
                changed = true;
            }
            if meta.last_foreign_app_id != cur_app_id {
                meta.last_foreign_app_id = cur_app_id.clone();
                if let Some(ref handle) = meta.foreign_handle {
                    handle.send_app_id(&cur_app_id);
                }
                changed = true;
            }
            if changed {
                if let Some(ref handle) = meta.foreign_handle {
                    handle.send_done();
                }
                // The taskbar / Alt-Tab only re-read titles on windows_changed;
                // without this they showed the previous title until the next focus change.
                self.notify_shell("windows_changed");
            }
        }
    }

    pub fn handle_xdg_commit(&mut self, surface: &WlSurface) {
        let window = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == surface)
                    .unwrap_or(false)
            })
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

            let key = Self::surface_key(surface);
            if self
                .active_toplevel_drag
                .as_ref()
                .is_some_and(|d| !d.ended && d.surface_key.as_ref() == Some(&key))
            {
                self.position_dragged_toplevel(self.pointer_location);
            }

            with_states(surface, |states| {
                let _guard = states.cached_state.get::<SurfaceCachedState>();
            });

            // On first real non-zero geometry commit: center transient dialogs over parent,
            // fulfill deferred `center=true` rules, and clamp floating windows into work area.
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
                    let parent_wl = with_states(surface, |states| {
                        states
                            .data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| d.lock().unwrap().parent.clone())
                    });
                    let parent_win = parent_wl.and_then(|pwl| {
                        self.space
                            .elements()
                            .find(|w| {
                                w.toplevel()
                                    .map(|t| t.wl_surface() == &pwl)
                                    .unwrap_or(false)
                            })
                            .cloned()
                    });
                    // The output the window was placed on: its cascade slot lies inside
                    // that output's work area, while the centre of a window that is too
                    // large may already be on the neighbouring output. Dialogs go where
                    // their parent is.
                    let placed = self.space.element_location(&window);
                    let out = match (&parent_win, placed) {
                        (Some(parent), _) => self.output_for_window(parent),
                        (None, Some(loc)) => self.output_at(loc.to_f64()),
                        (None, None) => self.active_output(),
                    };
                    let area = self.usable_work_area_for(out.as_ref());
                    let tb_h = self.window_frame(&window).titlebar;

                    // The size the window is going to have: the one a window rule just
                    // asked for, else the one the client chose — shrunk to the work area
                    // if it is larger (small or highly scaled screens).
                    let asked = window
                        .toplevel()
                        .and_then(|t| t.with_pending_state(|s| s.size))
                        .filter(|s| s.w > 0 && s.h > 0);
                    let wanted = asked.unwrap_or(geo_size);
                    let mut target = placed.unwrap_or(area.loc);
                    let size = self
                        .fit_floating_window(
                            &window,
                            out.as_ref(),
                            Rectangle::new(target, wanted),
                            Placement::Inside,
                        )
                        .size;
                    if let Some(parent_win) = parent_win {
                        if let Some(ploc) = self.space.element_location(&parent_win) {
                            let psize = parent_win.geometry().size;
                            target.x = ploc.x + (psize.w - size.w) / 2;
                            target.y = ploc.y + (psize.h - size.h) / 2;
                        }
                    } else if wants_center {
                        target.x = area.loc.x + (area.size.w - size.w) / 2;
                        target.y = area.loc.y + tb_h + (area.size.h - size.h - tb_h) / 2;
                    }

                    let fitted = self.fit_floating_window(
                        &window,
                        out.as_ref(),
                        Rectangle::new(target, wanted),
                        Placement::Inside,
                    );
                    if fitted.size != wanted {
                        Self::request_floating_size(&window, fitted.size);
                    }
                    self.space.map_element(window.clone(), fitted.loc, true);
                }
            }

            let anchor = self.window_meta.get(&key).and_then(|meta| {
                let anchor = meta.resize_anchor?;
                let done = anchor
                    .until
                    .is_some_and(|last| meta.last_acked_serial.is_some_and(|s| s >= last));
                Some((anchor, done))
            });
            if let (Some((anchor, done)), Some(loc)) =
                (anchor, self.space.element_location(&window))
            {
                if geo_size.w > 0 && geo_size.h > 0 {
                    let new_loc = anchor.location(loc, geo_size);
                    if new_loc != loc {
                        self.relocate_window(&window, new_loc);
                    }
                    if let Some(meta) = self.window_meta.get_mut(&key) {
                        meta.resize_anchor = (!done).then_some(anchor);
                    }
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
            // The stacking order was settled when the move was requested; a background
            // window that is merely re-laid out must not jump above the focused one.
            if let Some(new_loc) = apply_loc {
                self.relocate_window(&window, new_loc);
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
        for daemon in [&mut self.shell, &mut self.xwayland, &mut self.polkit_agent] {
            daemon.stop();
        }
        // Ends graphical-session.target, so portals bound to this display stop too.
        if self.greeter_cmd.is_none() && Self::owns_graphical_session() {
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "--no-block", "stop", "vexel-session.target"])
                .status();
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
pub(crate) mod tests {
    use super::*;

    use smithay::backend::renderer::element::{solid::SolidColorRenderElement, Element, Kind};
    use smithay::output::{Mode as OutputMode, PhysicalProperties, Subpixel};
    use smithay::reexports::calloop::EventLoop;
    use smithay::utils::{Scale, Transform};

    pub(crate) fn make_test_state() -> (
        EventLoop<'static, VexelState>,
        Display<VexelState>,
        VexelState,
    ) {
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
        let e1 = SolidColorRenderElement::from_buffer(
            &chrome.borders[0],
            (10, 20),
            scale,
            col[3],
            Kind::Unspecified,
        );

        // Unchanged second frame MUST keep exact same Id and CommitCounter (zero damage!)
        chrome.borders[0].update(size, col);
        let e2 = SolidColorRenderElement::from_buffer(
            &chrome.borders[0],
            (10, 20),
            scale,
            col[3],
            Kind::Unspecified,
        );
        assert_eq!(e1.id(), e2.id());
        assert_eq!(e1.current_commit(), e2.current_commit());

        // Changing size MUST keep the same Id but increment CommitCounter
        chrome.borders[0].update((900, 2), col);
        let e3 = SolidColorRenderElement::from_buffer(
            &chrome.borders[0],
            (10, 20),
            scale,
            col[3],
            Kind::Unspecified,
        );
        assert_eq!(e1.id(), e3.id());
        assert_ne!(e1.current_commit(), e3.current_commit());
    }

    #[test]
    fn virtual_desktops_snap_ratios_and_ipc_work_end_to_end() {
        let (_ev, _disp, mut state) = make_test_state();
        let out = state.primary_output().unwrap();

        // Virtual desktop IPC & wraparound
        assert_eq!(state.desktop_state_info().active, 1);
        let resp =
            state.handle_ipc_request(IpcRequest::new(1, IpcMethod::SwitchDesktop { desktop: 3 }));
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
        assert_eq!(
            left_default.loc.x + left_default.size.w,
            right_default.loc.x
        );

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
        let bad_scale =
            state.handle_ipc_request(IpcRequest::new(3, IpcMethod::SetScale { scale: 9.0 }));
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

        let restart_resp =
            state.handle_ipc_request(IpcRequest::new(2, IpcMethod::RestartShell { bin: None }));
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
        assert!(
            state.should_exit,
            "compositor should exit promptly once greeter command terminates"
        );
        let _ = &mut display;
    }

    #[test]
    fn debug_dump_returns_full_compositor_snapshot() {
        let (_event_loop, _display, mut state) = make_test_state();
        let gen_before = state.damage_generation;
        let resp = state.handle_ipc_request(IpcRequest::new(42, IpcMethod::DebugDump));
        assert!(resp.error.is_none());
        assert_eq!(
            state.damage_generation, gen_before,
            "DebugDump should not mark damage dirty"
        );
        let snap: DebugSnapshot = serde_json::from_value(resp.result.unwrap()).unwrap();
        assert_eq!(snap.compositor, "vexel-wm");
        assert!(!snap.outputs.is_empty());
        assert_eq!(snap.desktops.active, 1);
    }

    #[test]
    fn apps_started_by_the_user_get_an_activation_token() {
        let (_event_loop, _display, mut state) = make_test_state();
        // The program does not exist: only the token bookkeeping is under test.
        state.spawn_command("vexel-test-no-such-program");
        assert_eq!(state.xdg_activation_state.tokens().count(), 0);
        state.spawn_user_command("vexel-test-no-such-program");
        state.spawn_user_command("vexel-test-no-such-program");
        let tokens: Vec<_> = state.xdg_activation_state.tokens().collect();
        assert_eq!(tokens.len(), 2, "one fresh token per launch");
        assert_ne!(tokens[0].0.as_str(), tokens[1].0.as_str());
    }

    #[test]
    fn single_output_scale_does_not_deadlock_on_layer_map() {
        let (_event_loop, _display, mut state) = make_test_state();
        // Used to hold the layer-map lock while relayout_outputs locked it again.
        assert!(state.apply_single_output_scale("TEST-1", 1.5));
        assert_eq!(state.outputs[0].current_scale().fractional_scale(), 1.5);
        assert_eq!(state.theme.typography.ui_scale, 1.5);
    }

    #[test]
    fn theme_switch_keeps_live_output_scale() {
        let (_event_loop, _display, mut state) = make_test_state();
        // Auto-DPI picked 1.75 while vexel.kdl only carries the fallback `ui { scale }`.
        state.config.ui_scale = Some(1.25);
        state.theme.typography.ui_scale = 1.75;
        state.load_theme("catppuccin-mocha").unwrap();
        assert_eq!(state.theme.typography.ui_scale, 1.75);
    }

    #[test]
    fn explicit_output_config_wins_over_learned_profile() {
        let (_event_loop, _display, mut state) = make_test_state();
        assert!(
            state.learned_profiles_path.is_none(),
            "tests must never write the state file"
        );
        let name = state.outputs[0].name();
        let (full_key, _) = state.active_output_profile_keys();

        // Nothing learned: effective config equals the explicit one.
        assert_eq!(state.merge_output_profile_into_config(), None);

        state.explicit_outputs.insert(
            name.clone(),
            vexel_protocol::OutputConfig {
                scale: Some(1.25),
                ..Default::default()
            },
        );
        state.explicit_output_scales.insert(name.clone(), 1.25);
        let mut learned = HashMap::new();
        learned.insert(
            name.clone(),
            vexel_protocol::OutputConfig {
                scale: Some(2.0),
                x: Some(100),
                y: Some(50),
                primary: true,
                mode: Some("1920x1080@60".into()),
                ..Default::default()
            },
        );
        state
            .learned_profiles
            .profiles
            .insert(full_key.clone(), learned);

        assert_eq!(state.merge_output_profile_into_config(), Some(full_key));
        let eff = state.config.outputs.get(&name).unwrap();
        assert_eq!(eff.scale, Some(1.25), "explicit scale wins");
        assert_eq!(
            (eff.x, eff.y),
            (Some(100), Some(50)),
            "learned position fills the gap"
        );
        assert_eq!(eff.mode.as_deref(), Some("1920x1080@60"));
        assert!(eff.primary);
        assert_eq!(state.config.output_scales.get(&name), Some(&1.25));
        // The explicit copy is never polluted by learned values.
        assert_eq!(state.explicit_outputs.get(&name).unwrap().x, None);

        // Without a state file path nothing is scheduled to be written.
        state.remember_output_layout();
        assert!(state.profile_snapshot_timer.is_none());
    }

    /// Minimal Wayland client speaking the wire format by hand, so window management can
    /// be tested against real xdg toplevels without a display or a client library.
    struct WireClient {
        stream: UnixStream,
        next_id: u32,
        compositor: u32,
        wm_base: u32,
        globals: HashMap<String, u32>,
    }

    fn wire_msg(object: u32, opcode: u16, args: &[u8]) -> Vec<u8> {
        let size = (8 + args.len()) as u32;
        let mut msg = Vec::with_capacity(size as usize);
        msg.extend_from_slice(&object.to_ne_bytes());
        msg.extend_from_slice(&((size << 16) | opcode as u32).to_ne_bytes());
        msg.extend_from_slice(args);
        msg
    }

    fn wire_str(text: &str) -> Vec<u8> {
        let mut out = ((text.len() + 1) as u32).to_ne_bytes().to_vec();
        out.extend_from_slice(text.as_bytes());
        out.push(0);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        out
    }

    fn pump(display: &mut Display<VexelState>, state: &mut VexelState) {
        display.dispatch_clients(state).unwrap();
        display.flush_clients().unwrap();
    }

    impl WireClient {
        fn connect(display: &mut Display<VexelState>, state: &mut VexelState) -> Self {
            use std::io::Read;
            let (server, client) = UnixStream::pair().unwrap();
            display
                .handle()
                .insert_client(server, new_client_state())
                .unwrap();
            let mut this = Self {
                stream: client,
                next_id: 3,
                compositor: 0,
                wm_base: 0,
                globals: HashMap::new(),
            };
            // wl_display.get_registry(2)
            this.send(wire_msg(1, 1, &2u32.to_ne_bytes()));
            pump(display, state);

            this.stream.set_nonblocking(true).unwrap();
            let mut events = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n) = this.stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                events.extend_from_slice(&chunk[..n]);
            }
            let word = |at: usize| u32::from_ne_bytes(events[at..at + 4].try_into().unwrap());
            let mut at = 0;
            let mut globals: HashMap<String, u32> = HashMap::new();
            while at + 8 <= events.len() {
                let object = word(at);
                let size = (word(at + 4) >> 16) as usize;
                let opcode = word(at + 4) & 0xffff;
                if object == 2 && opcode == 0 {
                    let name = word(at + 8);
                    let len = word(at + 12) as usize;
                    let iface =
                        String::from_utf8_lossy(&events[at + 16..at + 16 + len - 1]).into_owned();
                    globals.insert(iface, name);
                }
                at += size.max(8);
            }
            this.compositor = this.bind(globals["wl_compositor"], "wl_compositor");
            this.wm_base = this.bind(globals["xdg_wm_base"], "xdg_wm_base");
            this.globals = globals;
            pump(display, state);
            this
        }

        /// The events the compositor sent since the last call, as `(object, opcode)`.
        fn events(&mut self) -> Vec<(u32, u32)> {
            use std::io::Read;
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n) = self.stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..n]);
            }
            let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
            let mut events = Vec::new();
            let mut at = 0;
            while at + 8 <= bytes.len() {
                events.push((word(at), word(at + 4) & 0xffff));
                at += ((word(at + 4) >> 16) as usize).max(8);
            }
            events
        }

        /// Puts up a bottom panel (40 px exclusive zone) on the output under the pointer
        /// and returns its `zwlr_layer_surface_v1` id.
        fn panel(&mut self, display: &mut Display<VexelState>, state: &mut VexelState) -> u32 {
            let layer_shell = self.bind(self.globals["zwlr_layer_shell_v1"], "zwlr_layer_shell_v1");
            let surface = self.new_id();
            self.send(wire_msg(self.compositor, 0, &surface.to_ne_bytes()));
            let layer_surface = self.new_id();
            // get_layer_surface(id, surface, output = null, layer = top, namespace)
            let mut args = layer_surface.to_ne_bytes().to_vec();
            args.extend(surface.to_ne_bytes());
            args.extend(0u32.to_ne_bytes());
            args.extend(2u32.to_ne_bytes());
            args.extend(wire_str("vexel-panel"));
            self.send(wire_msg(layer_shell, 0, &args));
            // set_size(0, 40), set_anchor(bottom | left | right), set_exclusive_zone(40)
            let mut size = 0u32.to_ne_bytes().to_vec();
            size.extend(40u32.to_ne_bytes());
            self.send(wire_msg(layer_surface, 0, &size));
            self.send(wire_msg(layer_surface, 1, &14u32.to_ne_bytes()));
            self.send(wire_msg(layer_surface, 2, &40i32.to_ne_bytes()));
            // wl_surface.commit
            self.send(wire_msg(surface, 6, &[]));
            pump(display, state);
            layer_surface
        }

        fn send(&mut self, msg: Vec<u8>) {
            self.stream.write_all(&msg).unwrap();
        }

        /// Attaches a new `w`x`h` buffer to the window's surface and commits it, as a client
        /// does that has drawn itself in this size.
        fn draw(
            &mut self,
            display: &mut Display<VexelState>,
            state: &mut VexelState,
            surface: u32,
            size: (i32, i32),
        ) {
            let buffer = self.buffer(size);
            // wl_surface.attach(buffer, 0, 0), commit
            let mut args = buffer.to_ne_bytes().to_vec();
            args.extend([0u8; 8]);
            self.send(wire_msg(surface, 1, &args));
            self.send(wire_msg(surface, 6, &[]));
            pump(display, state);
        }

        /// A `wl_buffer` of its own shared memory.
        fn buffer(&mut self, (w, h): (i32, i32)) -> u32 {
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            let bytes = w * h * 4;
            let memory = unsafe {
                let fd = libc::memfd_create(c"vexel-wm-test".as_ptr(), libc::MFD_CLOEXEC);
                assert!(fd >= 0 && libc::ftruncate(fd, bytes as libc::off_t) == 0);
                OwnedFd::from_raw_fd(fd)
            };
            let shm = self.bind(self.globals["wl_shm"], "wl_shm");
            // wl_shm.create_pool(id, fd, size): the fd goes along with the message.
            let pool = self.new_id();
            let mut args = pool.to_ne_bytes().to_vec();
            args.extend(bytes.to_ne_bytes());
            let mut msg = wire_msg(shm, 0, &args);
            unsafe {
                let mut iov = libc::iovec {
                    iov_base: msg.as_mut_ptr().cast(),
                    iov_len: msg.len(),
                };
                let mut control = [0u64; 4];
                let mut header: libc::msghdr = std::mem::zeroed();
                header.msg_iov = &mut iov;
                header.msg_iovlen = 1;
                header.msg_control = control.as_mut_ptr().cast();
                header.msg_controllen = libc::CMSG_SPACE(4) as _;
                let cmsg = libc::CMSG_FIRSTHDR(&header);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(4) as _;
                libc::CMSG_DATA(cmsg)
                    .cast::<i32>()
                    .write_unaligned(memory.as_raw_fd());
                let sent = libc::sendmsg(self.stream.as_raw_fd(), &header, 0);
                assert_eq!(sent, msg.len() as isize);
            }
            // wl_shm_pool.create_buffer(id, offset, width, height, stride, xrgb8888)
            let buffer = self.new_id();
            let mut args = buffer.to_ne_bytes().to_vec();
            for v in [0, w, h, w * 4, 1] {
                args.extend(v.to_ne_bytes());
            }
            self.send(wire_msg(pool, 0, &args));
            buffer
        }

        /// Acknowledges the latest configure of `xdg_surface` (`xdg_surface.configure`).
        fn ack(
            &mut self,
            display: &mut Display<VexelState>,
            state: &mut VexelState,
            xdg_surface: u32,
        ) {
            use std::io::Read;
            display.flush_clients().unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = self.stream.read(&mut chunk) {
                bytes.extend_from_slice(&chunk[..n]);
            }
            let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
            let (mut at, mut serial) = (0, None);
            while at + 8 <= bytes.len() {
                if (word(at), word(at + 4) & 0xffff) == (xdg_surface, 0) {
                    serial = Some(word(at + 8));
                }
                at += ((word(at + 4) >> 16) as usize).max(8);
            }
            let serial = serial.expect("a configure to acknowledge");
            self.send(wire_msg(xdg_surface, 4, &serial.to_ne_bytes()));
            pump(display, state);
        }

        fn new_id(&mut self) -> u32 {
            self.next_id += 1;
            self.next_id - 1
        }

        fn bind(&mut self, name: u32, interface: &str) -> u32 {
            let id = self.new_id();
            let mut args = name.to_ne_bytes().to_vec();
            args.extend(wire_str(interface));
            args.extend(1u32.to_ne_bytes());
            args.extend(id.to_ne_bytes());
            self.send(wire_msg(2, 0, &args));
            id
        }

        /// Creates an xdg toplevel and returns `(xdg_toplevel id, compositor window)`.
        fn toplevel(
            &mut self,
            display: &mut Display<VexelState>,
            state: &mut VexelState,
        ) -> (u32, Window) {
            let before: Vec<Window> = state.space.elements().cloned().collect();
            let surface = self.new_id();
            self.send(wire_msg(self.compositor, 0, &surface.to_ne_bytes()));
            let xdg_surface = self.new_id();
            let mut args = xdg_surface.to_ne_bytes().to_vec();
            args.extend(surface.to_ne_bytes());
            self.send(wire_msg(self.wm_base, 2, &args));
            let toplevel = self.new_id();
            self.send(wire_msg(xdg_surface, 1, &toplevel.to_ne_bytes()));
            pump(display, state);
            let window = state
                .space
                .elements()
                .find(|w| !before.contains(w))
                .cloned()
                .expect("compositor mapped the new toplevel");
            (toplevel, window)
        }
    }

    fn meta_of<'a>(state: &'a VexelState, window: &Window) -> &'a WindowMeta {
        &state.window_meta[&VexelState::window_key(window).unwrap()]
    }

    fn stack(state: &VexelState) -> Vec<u64> {
        state
            .space
            .elements()
            .map(|w| meta_of(state, w).id)
            .collect()
    }

    #[test]
    fn output_relayout_keeps_maximized_and_fullscreen_windows() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, maximized) = client.toplevel(&mut display, &mut state);
        let (_, fullscreen) = client.toplevel(&mut display, &mut state);
        let out = state.primary_output().unwrap();

        state.snap_window(&maximized, SnapZone::Maximize);
        state.set_window_fullscreen(&fullscreen, Some(&out), true);
        assert_eq!(meta_of(&state, &maximized).snap, Some(SnapZone::Maximize));
        assert!(state.window_is_fullscreen(&fullscreen));

        // Hotplug, scale and mode changes all end in this re-layout. It used to toggle
        // maximized windows back to floating and to throw fullscreen ones out.
        state.clamp_windows_to_outputs();
        assert!(state.apply_single_output_scale("TEST-1", 1.5));

        assert_eq!(meta_of(&state, &maximized).snap, Some(SnapZone::Maximize));
        assert!(state.window_is_fullscreen(&fullscreen));
        assert!(!state.window_has_ssd(&fullscreen));
    }

    /// The size the client was last asked to have.
    fn asked_size(window: &Window) -> Size<i32, Logical> {
        window
            .toplevel()
            .unwrap()
            .with_pending_state(|s| s.size)
            .unwrap()
    }

    #[test]
    fn a_late_panel_keeps_the_bottom_of_floating_windows_visible() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let mut open = |size| {
            let (id, window) = client.toplevel(&mut display, &mut state);
            state.set_window_ssd(window.toplevel().unwrap(), true);
            client.send(wire_msg(id - 2, 6, &[]));
            pump(&mut display, &mut state);
            client.ack(&mut display, &mut state, id - 1);
            client.draw(&mut display, &mut state, id - 2, size);
            window
        };
        // The live installer starts before the taskbar. Its first resize to the
        // whole output can still be in flight when the panel claims its space.
        let installer = open((980, 1500));
        let low = open((800, 600));
        let partly_offscreen = open((600, 400));
        let frame = state.window_frame(&installer);
        let full_height = 1440 - frame.titlebar - 2 * frame.border;
        assert_eq!(asked_size(&installer), Size::from((980, full_height)));
        state.relocate_window(&low, (300, 840 - frame.border).into());
        state.relocate_window(&partly_offscreen, (400, 1100).into());
        let stacked = stack(&state);

        client.panel(&mut display, &mut state);
        assert_eq!(asked_size(&installer), Size::from((980, full_height - 40)));
        assert_eq!(
            state.space.element_location(&low),
            Some((300, 800 - frame.border).into())
        );
        assert_eq!(
            state.space.element_location(&partly_offscreen),
            Some((400, 1100).into())
        );
        assert_eq!(stack(&state), stacked);
    }

    #[test]
    fn snapped_windows_follow_a_panel_that_comes_and_goes() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, maximized) = client.toplevel(&mut display, &mut state);
        let (_, left) = client.toplevel(&mut display, &mut state);
        let (_, hidden) = client.toplevel(&mut display, &mut state);
        let (_, fullscreen) = client.toplevel(&mut display, &mut state);
        let (_, floating) = client.toplevel(&mut display, &mut state);
        let out = state.primary_output().unwrap();
        state.snap_window(&maximized, SnapZone::Maximize);
        state.snap_window(&left, SnapZone::Left);
        state.snap_window(&hidden, SnapZone::Maximize);
        state.minimize_window(&hidden);
        state.set_window_fullscreen(&fullscreen, Some(&out), true);
        let floating_at = state.space.element_location(&floating);
        let stacked = stack(&state);
        assert_eq!(asked_size(&maximized), Size::from((2560, 1440)));

        // The panel shows up after the windows were maximized (autostart, monitor back).
        let panel = client.panel(&mut display, &mut state);
        assert_eq!(asked_size(&maximized), Size::from((2560, 1400)));
        assert_eq!(asked_size(&left), Size::from((1280, 1400)));
        assert_eq!(asked_size(&hidden), Size::from((2560, 1400)));
        assert!(state.window_is_minimized(&hidden), "stays minimized");
        assert_eq!(asked_size(&fullscreen), Size::from((2560, 1440)));
        assert!(state.window_is_fullscreen(&fullscreen));
        assert_eq!(state.space.element_location(&floating), floating_at);
        assert_eq!(stack(&state), stacked);

        // It gets higher (taskbar height in the settings), then the shell goes away.
        client.send(wire_msg(panel, 2, &64i32.to_ne_bytes()));
        client.send(wire_msg(panel - 1, 6, &[]));
        pump(&mut display, &mut state);
        assert_eq!(asked_size(&maximized), Size::from((2560, 1376)));
        client.send(wire_msg(panel, 7, &[]));
        pump(&mut display, &mut state);
        assert_eq!(asked_size(&maximized), Size::from((2560, 1440)));
    }

    #[test]
    fn fullscreen_returns_to_the_previous_snap_zone() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        let out = state.primary_output().unwrap();
        let floating = state.space.element_location(&window).unwrap();

        // `unset_fullscreen` for a window that is not fullscreen changes nothing (it used
        // to resize the window to the fallback geometry).
        state.set_window_fullscreen(&window, None, false);
        assert_eq!(meta_of(&state, &window).snap, None);
        assert!(meta_of(&state, &window).pending_location.is_none());

        state.snap_window(&window, SnapZone::Maximize);
        let saved = meta_of(&state, &window).saved_geometry;
        assert_eq!(saved.map(|r| r.loc), Some(floating));

        state.set_window_fullscreen(&window, Some(&out), true);
        state.set_window_fullscreen(&window, None, false);
        assert!(!state.window_is_fullscreen(&window));
        assert_eq!(
            meta_of(&state, &window).snap,
            Some(SnapZone::Maximize),
            "a maximized window is maximized again after fullscreen"
        );
        assert_eq!(
            meta_of(&state, &window).saved_geometry,
            saved,
            "the floating geometry survives the fullscreen round trip"
        );

        // Snapping out of fullscreen keeps the floating geometry too.
        state.set_window_fullscreen(&window, Some(&out), true);
        state.snap_window(&window, SnapZone::Left);
        assert!(!state.window_is_fullscreen(&window));
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Left));
        assert_eq!(meta_of(&state, &window).saved_geometry, saved);
    }

    #[test]
    fn a_restored_floating_size_is_fitted_to_the_work_area() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        let out = state.primary_output().unwrap();
        let area = state.usable_work_area_for(Some(&out));
        let key = VexelState::window_key(&window).unwrap();
        let pending_size = |window: &Window| {
            window
                .toplevel()
                .unwrap()
                .with_pending_state(|s| s.size)
                .unwrap()
        };

        // Maximized on a large screen; the screen it is restored on is smaller than the
        // floating geometry it remembers (other monitor, higher scale).
        state.snap_window(&window, SnapZone::Maximize);
        let remembered = Rectangle::new((3000, 2000).into(), (4000, 3000).into());
        state.window_meta.get_mut(&key).unwrap().saved_geometry = Some(remembered);
        state.snap_window(&window, SnapZone::Maximize);
        assert_eq!(meta_of(&state, &window).snap, None);
        let (_, loc, _) = meta_of(&state, &window).pending_location.unwrap();
        assert_eq!(Rectangle::new(loc, pending_size(&window)), area);

        // The same when it leaves fullscreen.
        state.set_window_fullscreen(&window, Some(&out), true);
        state.window_meta.get_mut(&key).unwrap().saved_geometry = Some(remembered);
        state.set_window_fullscreen(&window, None, false);
        let (_, loc, _) = meta_of(&state, &window).pending_location.unwrap();
        assert_eq!(Rectangle::new(loc, pending_size(&window)), area);

        // A remembered geometry that fits comes back unchanged.
        state.snap_window(&window, SnapZone::Left);
        let fits = Rectangle::new((200, 150).into(), (900, 600).into());
        state.window_meta.get_mut(&key).unwrap().saved_geometry = Some(fits);
        state.snap_window(&window, SnapZone::Maximize);
        state.snap_window(&window, SnapZone::Maximize);
        let (_, loc, _) = meta_of(&state, &window).pending_location.unwrap();
        assert_eq!(Rectangle::new(loc, pending_size(&window)), fits);
    }

    #[test]
    fn client_maximize_requests_do_not_toggle() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);

        // xdg_toplevel.set_maximized twice: still maximized.
        client.send(wire_msg(toplevel, 9, &[]));
        client.send(wire_msg(toplevel, 9, &[]));
        pump(&mut display, &mut state);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));

        // xdg_toplevel.unset_fullscreen on a window that is not fullscreen: no effect.
        client.send(wire_msg(toplevel, 12, &[]));
        pump(&mut display, &mut state);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));

        // xdg_toplevel.unset_maximized restores it.
        client.send(wire_msg(toplevel, 10, &[]));
        pump(&mut display, &mut state);
        assert_eq!(meta_of(&state, &window).snap, None);
    }

    #[test]
    fn relayout_and_background_close_keep_stack_and_focus() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, a) = client.toplevel(&mut display, &mut state);
        let (b_toplevel, b) = client.toplevel(&mut display, &mut state);
        let (_, c) = client.toplevel(&mut display, &mut state);
        let ids = [&a, &b, &c].map(|w| meta_of(&state, w).id);
        assert_eq!(stack(&state), ids);

        // Moving a background window must not raise it.
        state.relocate_window(&a, (300, 300).into());
        assert_eq!(state.space.element_location(&a), Some((300, 300).into()));
        assert_eq!(stack(&state), ids);

        // A re-applied snap zone (output change) leaves the stack alone as well.
        state.snap_window(&a, SnapZone::Left);
        state.focus_window(&c, smithay::utils::SERIAL_COUNTER.next_serial());
        assert_eq!(stack(&state), [ids[1], ids[0], ids[2]]);
        state.clamp_windows_to_outputs();
        assert_eq!(stack(&state), [ids[1], ids[0], ids[2]]);

        // Focus without raise (focus follows mouse), then a background window closes:
        // the focused window keeps the keyboard instead of the top of the stack taking it.
        state.focus_window_no_raise(&a, smithay::utils::SERIAL_COUNTER.next_serial());
        assert_eq!(state.focused_window().as_ref(), Some(&a));
        client.send(wire_msg(b_toplevel, 0, &[]));
        pump(&mut display, &mut state);
        assert_eq!(stack(&state), [ids[0], ids[2]]);
        assert_eq!(state.focused_window().as_ref(), Some(&a));

        // The focused window closing still hands the focus to the top of the stack.
        let _ = b;
        state.minimize_window(&a);
        assert_eq!(state.focused_window().as_ref(), Some(&c));
    }

    /// One more monitor, to the right of the others.
    fn add_output(state: &mut VexelState, name: &str, size: (i32, i32)) -> Output {
        let output = Output::new(
            name.into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "VEXEL".into(),
                model: "Test".into(),
            },
        );
        output.change_current_state(
            Some(OutputMode {
                size: size.into(),
                refresh: 60_000,
            }),
            Some(Transform::Normal),
            Some(smithay::output::Scale::Fractional(1.0)),
            None,
        );
        state.outputs.push(output.clone());
        state.relayout_outputs();
        output
    }

    /// Where the window is going to be once the client has its new size.
    fn destination(state: &VexelState, window: &Window) -> Rectangle<i32, Logical> {
        let loc = match meta_of(state, window).pending_location {
            Some((_, loc, _)) => loc,
            None => state.space.element_location(window).unwrap(),
        };
        Rectangle::new(loc, asked_size(window))
    }

    #[test]
    fn shell_menus_open_on_the_monitor_that_was_clicked() {
        let (_ev, _display, mut state) = make_test_state();
        let first = state.primary_output().unwrap();
        let second = add_output(&mut state, "TEST-2", (1920, 1080));
        let left = state.space.output_geometry(&second).unwrap().loc.x;
        assert!(left > 0);
        assert_eq!(
            state.shell_menu_anchor((300.0, 200.0).into()),
            format!("300 200 {}", first.name())
        );
        assert_eq!(
            state.shell_menu_anchor((left as f64 + 300.0, 200.0).into()),
            "300 200 TEST-2"
        );
    }

    #[test]
    fn windows_keep_their_state_on_the_way_to_another_monitor() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        let first = state.primary_output().unwrap();
        let second = add_output(&mut state, "TEST-2", (1920, 1080));
        let geometry = |state: &VexelState, o: &Output| state.space.output_geometry(o).unwrap();

        state.snap_window(&window, SnapZone::Maximize);
        state.move_window_to_monitor(&window, 1);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));
        assert_eq!(destination(&state, &window), geometry(&state, &second));
        // Pressed again before the client followed: on to the next one, round the end.
        state.move_window_to_monitor(&window, 1);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));
        assert_eq!(destination(&state, &window), geometry(&state, &first));

        state.set_window_fullscreen(&window, Some(&first), true);
        state.move_window_to_monitor(&window, 1);
        assert!(state.window_is_fullscreen(&window));
        assert_eq!(destination(&state, &window), geometry(&state, &second));
    }

    #[test]
    fn a_window_that_changes_monitors_is_painted_on_the_new_one_at_once() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        let (surface, xdg_surface) = (toplevel - 2, toplevel - 1);
        let second = add_output(&mut state, "TEST-2", (1920, 1080));
        client.send(wire_msg(surface, 6, &[]));
        pump(&mut display, &mut state);
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (800, 600));
        state.snap_window(&window, SnapZone::Maximize);
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (2560, 1440));

        // It goes over with the commit that has the new size. Nothing else happens then.
        state.move_window_to_monitor(&window, 1);
        client.ack(&mut display, &mut state, xdg_surface);
        state.mark_dirty();
        let before = state.output_damage_generation("TEST-2");
        client.draw(&mut display, &mut state, surface, (1920, 1080));
        let at = state.space.element_location(&window).unwrap();
        assert_eq!(at, state.space.output_geometry(&second).unwrap().loc);
        assert_ne!(state.output_damage_generation("TEST-2"), before);
    }

    #[test]
    fn snapping_on_at_the_edge_goes_to_the_monitor_on_that_side() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        add_output(&mut state, "TEST-2", (1920, 1080));
        add_output(&mut state, "TEST-3", (1280, 1024));
        // From left to right: TEST-1, TEST-2 (primary), TEST-3.
        state.outputs.swap(0, 1);
        let half = |state: &VexelState, name: &str, right: bool| {
            let mut g = state
                .space
                .output_geometry(&state.output_by_name(name).unwrap())
                .unwrap();
            g.size.w /= 2;
            g.loc.x += if right { g.size.w } else { 0 };
            g
        };

        state.smart_keyboard_snap(&window, SnapZone::Right);
        assert_eq!(destination(&state, &window), half(&state, "TEST-1", true));
        for (name, right) in [
            ("TEST-2", false),
            ("TEST-2", true),
            ("TEST-3", false),
            ("TEST-3", true),
            ("TEST-1", false),
        ] {
            state.smart_keyboard_snap(&window, SnapZone::Right);
            assert_eq!(destination(&state, &window), half(&state, name, right));
        }
        for (name, right) in [("TEST-3", true), ("TEST-3", false), ("TEST-2", true)] {
            state.smart_keyboard_snap(&window, SnapZone::Left);
            assert_eq!(destination(&state, &window), half(&state, name, right));
        }
    }

    #[test]
    fn the_closed_laptop_panel_is_not_part_of_the_desktop() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        // The panel comes first and is the primary monitor, the smaller external one second.
        let first = state.primary_output().unwrap();
        state.remove_output(&first);
        let panel = add_output(&mut state, "eDP-1", (2560, 1440));
        let external = add_output(&mut state, "DP-1", (1920, 1080));
        let geometry = |state: &VexelState, o: &Output| state.space.output_geometry(o).unwrap();

        let (_, maximized) = client.toplevel(&mut display, &mut state);
        let (_, fullscreen) = client.toplevel(&mut display, &mut state);
        let (_, floating) = client.toplevel(&mut display, &mut state);
        let (_, elsewhere) = client.toplevel(&mut display, &mut state);
        state.snap_window(&maximized, SnapZone::Maximize);
        state.set_window_fullscreen(&fullscreen, Some(&panel), true);
        state.relocate_window(&floating, (900, 1200).into());
        state.relocate_window(&elsewhere, (2560 + 300, 200).into());
        state.pointer_location = (100.0, 1300.0).into();

        state.handle_lid_switch(true);
        assert_eq!(state.outputs, vec![external.clone()]);
        assert!(!state.dpms_off, "the external monitor stays on");
        let area = geometry(&state, &external);
        assert_eq!(meta_of(&state, &maximized).snap, Some(SnapZone::Maximize));
        assert_eq!(destination(&state, &maximized), area);
        assert!(state.window_is_fullscreen(&fullscreen));
        assert_eq!(destination(&state, &fullscreen), area);
        assert!(area.contains(state.space.element_location(&floating).unwrap()));
        // A window on the external monitor stays where it was on it.
        assert_eq!(
            state.space.element_location(&elsewhere).unwrap() - area.loc,
            Point::from((300, 200))
        );
        assert!(area.to_f64().contains(state.pointer_location));
        // Neither the pointer nor a window gets onto the dark panel.
        state.move_window_to_monitor(&maximized, 1);
        assert_eq!(destination(&state, &maximized), area);

        state.handle_lid_switch(false);
        assert_eq!(state.outputs, vec![panel.clone(), external.clone()]);
        assert_eq!(geometry(&state, &panel).loc, Point::from((0, 0)));
        assert_eq!(geometry(&state, &external).loc, Point::from((2560, 0)));
        assert_eq!(
            state.space.element_location(&elsewhere),
            Some((2560 + 300, 200).into())
        );
    }

    #[test]
    fn a_closed_laptop_gets_its_panel_back_when_the_monitor_is_unplugged() {
        let (_ev, _display, mut state) = make_test_state();
        let first = state.primary_output().unwrap();
        state.remove_output(&first);
        let panel = add_output(&mut state, "eDP-1", (2560, 1440));
        let external = add_output(&mut state, "DP-1", (1920, 1080));
        state.handle_lid_switch(true);

        // Unplugged (or only off for a moment): the panel is all there is, but stays dark.
        state.remove_output(&external);
        assert!(state.sync_lid_outputs());
        state.outputs_changed();
        assert_eq!(state.outputs, vec![panel.clone()]);
        assert!(state.dpms_off);

        // And back.
        state.outputs.push(external.clone());
        assert!(state.sync_lid_outputs());
        state.outputs_changed();
        assert_eq!(state.outputs, vec![external.clone()]);
        assert!(!state.dpms_off);

        // The panel itself reports as disconnected with the lid closed: gone for good.
        state.remove_output(&panel);
        state.handle_lid_switch(false);
        assert_eq!(state.outputs, vec![external]);
    }

    fn is_maximized(window: &Window) -> bool {
        window.toplevel().unwrap().with_pending_state(|s| {
            s.states.contains(xdg_toplevel::State::Maximized)
                || s.states.contains(xdg_toplevel::State::Fullscreen)
        })
    }

    #[test]
    fn a_window_resized_at_its_left_edge_keeps_the_right_one() {
        use smithay::backend::input::ButtonState;
        use smithay::input::pointer::{ButtonEvent, Focus, GrabStartData, MotionEvent};
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        let (surface, xdg_surface) = (toplevel - 2, toplevel - 1);
        client.send(wire_msg(surface, 6, &[]));
        pump(&mut display, &mut state);
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (800, 600));
        state.relocate_window(&window, (1000, 500).into());
        let place = |state: &VexelState| {
            let loc = state.space.element_location(&window).unwrap();
            let size = window.geometry().size;
            (loc.x, loc.y, loc.x + size.w, loc.y + size.h)
        };
        assert_eq!(place(&state), (1000, 500, 1800, 1100));

        // Dragged 200 px to the left and 100 px up, released before the client followed.
        let pointer = state.seat.get_pointer().unwrap();
        let serial = || smithay::utils::SERIAL_COUNTER.next_serial();
        let start_data = GrabStartData {
            focus: None,
            button: 0x110,
            location: (1000.0, 500.0).into(),
        };
        let grab = crate::grabs::ResizeSurfaceGrab {
            start_data,
            window: window.clone(),
            edges: crate::decorations::ResizeEdges {
                left: true,
                top: true,
                right: false,
                bottom: false,
            },
            initial_rect: Rectangle::new((1000, 500).into(), (800, 600).into()),
            last_sent_size: (800, 600).into(),
            pending_size: (800, 600).into(),
            last_configure: Instant::now() - Duration::from_millis(16),
            button: 0x110,
        };
        pointer.set_grab(&mut state, grab, serial(), Focus::Clear);
        for location in [(900.0, 450.0), (800.0, 400.0)] {
            let event = MotionEvent {
                location: location.into(),
                serial: serial(),
                time: 0,
            };
            pointer.motion(&mut state, None, &event);
        }
        // The client gets as far as the first step.
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (900, 650));
        assert_eq!(place(&state), (900, 450, 1800, 1100));
        let release = ButtonEvent {
            button: 0x110,
            state: ButtonState::Released,
            serial: serial(),
            time: 0,
        };
        pointer.button(&mut state, &release);
        assert_eq!(asked_size(&window), Size::from((1000, 700)));
        assert_eq!(place(&state), (900, 450, 1800, 1100));

        // It takes the last size over later on, rounded to whole lines like a terminal.
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (996, 690));
        assert_eq!(place(&state), (804, 410, 1800, 1100));

        // Resized by itself afterwards: it grows to the right and down again.
        client.draw(&mut display, &mut state, surface, (1100, 700));
        assert_eq!(place(&state), (804, 410, 1904, 1110));
    }

    #[test]
    fn a_window_dragged_out_right_after_a_resize_stays_under_the_pointer() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        let surface = toplevel - 2;
        client.draw(&mut display, &mut state, surface, (800, 600));
        let key = VexelState::window_key(&window).unwrap();
        state.window_meta.get_mut(&key).unwrap().resize_anchor = Some(ResizeAnchor {
            right: Some(2000),
            bottom: None,
            until: None,
        });
        // A tab strip dragged by its program (xdg-toplevel-drag), which redraws meanwhile.
        state.active_toplevel_drag = Some(ActiveToplevelDrag {
            data_source_id: key.clone(),
            surface_key: Some(key),
            x_offset: 10,
            y_offset: 10,
            ended: false,
        });
        state.pointer_location = (300.0, 200.0).into();
        client.draw(&mut display, &mut state, surface, (700, 500));
        assert_eq!(
            state.space.element_location(&window),
            Some((290, 190).into())
        );
    }

    #[test]
    fn a_resized_window_is_no_longer_maximized_for_the_client_either() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        let out = state.primary_output().unwrap();
        state.snap_window(&window, SnapZone::Maximize);
        assert!(is_maximized(&window));
        state.clear_window_snap(&window);
        assert!(!is_maximized(&window));

        // A click on the client's "maximize" does something again.
        client.send(wire_msg(toplevel, 9, &[]));
        pump(&mut display, &mut state);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));

        // The same for one that was fullscreen; it gets its title bar back.
        let key = VexelState::window_key(&window).unwrap();
        state.window_meta.get_mut(&key).unwrap().ssd = true;
        state.set_window_fullscreen(&window, Some(&out), true);
        state.clear_window_snap(&window);
        assert!(!is_maximized(&window));
        assert!(!state.window_is_fullscreen(&window));
        assert!(state.window_has_ssd(&window));
        assert_eq!(meta_of(&state, &window).fullscreen_saved_snap, None);
    }

    #[test]
    fn fullscreen_returns_to_the_size_a_snapped_window_was_dragged_to() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        let (surface, xdg_surface) = (toplevel - 2, toplevel - 1);
        client.send(wire_msg(surface, 6, &[]));
        pump(&mut display, &mut state);
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (800, 600));
        state.snap_window(&window, SnapZone::Left);
        client.ack(&mut display, &mut state, xdg_surface);
        client.draw(&mut display, &mut state, surface, (1280, 1440));

        // Resized at its right edge, then F11 on and off.
        state.clear_window_snap(&window);
        client.draw(&mut display, &mut state, surface, (1500, 1440));
        let dragged_to = Rectangle::new((0, 0).into(), (1500, 1440).into());
        state.set_window_fullscreen(&window, None, true);
        state.set_window_fullscreen(&window, None, false);
        assert_eq!(destination(&state, &window), dragged_to);
    }

    #[test]
    fn a_maximize_rule_does_not_restore_a_window_that_starts_maximized() {
        let (_ev, mut display, mut state) = make_test_state();
        let rule = r#"{"app_id":"player","snap":"maximize"}"#;
        state.config.window_rules = vec![serde_json::from_str(rule).unwrap()];
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        // xdg_toplevel.set_maximized before the program says what it is called.
        client.send(wire_msg(toplevel, 9, &[]));
        pump(&mut display, &mut state);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));
        // xdg_toplevel.set_app_id("player")
        client.send(wire_msg(toplevel, 3, &wire_str("player")));
        client.send(wire_msg(toplevel - 2, 6, &[]));
        pump(&mut display, &mut state);
        assert!(meta_of(&state, &window).rules_applied);
        assert_eq!(meta_of(&state, &window).snap, Some(SnapZone::Maximize));
        assert!(is_maximized(&window));
    }

    #[test]
    fn show_desktop_brings_back_only_what_it_hid() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, a) = client.toplevel(&mut display, &mut state);
        let (_, b) = client.toplevel(&mut display, &mut state);
        let hidden = |state: &VexelState| [&a, &b].map(|w| meta_of(state, w).minimized);
        state.minimize_window(&a);
        state.show_desktop_toggle();
        assert_eq!(hidden(&state), [true, true]);
        state.show_desktop_toggle();
        assert_eq!(hidden(&state), [true, false]);

        // Hidden together, then one of them opened and minimized by hand.
        state.focus_window(&a, smithay::utils::SERIAL_COUNTER.next_serial());
        state.show_desktop_toggle();
        state.focus_window(&a, smithay::utils::SERIAL_COUNTER.next_serial());
        state.minimize_window(&a);
        state.show_desktop_toggle();
        assert_eq!(hidden(&state), [true, false]);

        // All minimized by hand: there is nothing to bring back.
        state.minimize_window(&b);
        state.show_desktop_toggle();
        assert_eq!(hidden(&state), [true, true]);
    }

    #[test]
    fn what_is_dragged_is_shown_under_the_pointer() {
        use smithay::wayland::selection::data_device::ClientDndGrabHandler;
        let (_ev, mut display, mut state) = make_test_state();
        add_output(&mut state, "TEST-2", (1920, 1080));
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        let icon = client.new_id();
        client.send(wire_msg(client.compositor, 0, &icon.to_ne_bytes()));
        pump(&mut display, &mut state);
        let of_client = window.toplevel().unwrap().wl_surface().client().unwrap();
        let surface: WlSurface = of_client
            .object_from_protocol_id(&display.handle(), icon)
            .unwrap();
        let seat = state.seat.clone();

        ClientDndGrabHandler::started(&mut state, None, Some(surface.clone()), seat.clone());
        client.draw(&mut display, &mut state, icon, (100, 50));
        state.pointer_location = (2500.0, 300.0).into();
        let at = |state: &VexelState| state.dnd_icon_at().map(|(_, loc)| loc);
        assert_eq!(at(&state), Some((2500.0, 300.0).into()));

        // It reaches over to the monitor on the right: both are painted anew.
        let gens =
            |state: &VexelState| ["TEST-1", "TEST-2"].map(|o| state.output_damage_generation(o));
        state.mark_dirty();
        let before = gens(&state);
        state.mark_dnd_icon_dirty();
        let after = gens(&state);
        assert!(after[0] != before[0] && after[1] != before[1]);
        // Far from it, only the one it is on.
        state.pointer_location = (100.0, 300.0).into();
        state.mark_dnd_icon_dirty();
        assert!(gens(&state)[0] != after[0] && gens(&state)[1] == after[1]);

        // The program puts it to the upper left of the pointer: attach(null, -10, -20).
        let mut args = 0u32.to_ne_bytes().to_vec();
        args.extend((-10i32).to_ne_bytes());
        args.extend((-20i32).to_ne_bytes());
        client.send(wire_msg(icon, 1, &args));
        client.send(wire_msg(icon, 6, &[]));
        pump(&mut display, &mut state);
        assert_eq!(at(&state), Some((90.0, 280.0).into()));
        client.send(wire_msg(icon, 6, &[]));
        pump(&mut display, &mut state);
        assert_eq!(at(&state), Some((90.0, 280.0).into()), "moved only once");

        // Dropped, or the program is gone in the middle of it.
        ClientDndGrabHandler::dropped(&mut state, None, false, seat.clone());
        assert_eq!(at(&state), None);
        ClientDndGrabHandler::started(&mut state, None, Some(surface), seat);
        assert!(at(&state).is_some());
        drop(client);
        pump(&mut display, &mut state);
        assert_eq!(at(&state), None);
    }

    #[test]
    fn auto_suspend_counts_from_the_last_input_also_across_the_lock() {
        let (_ev, _display, mut state) = make_test_state();
        let ago = |secs| {
            Instant::now()
                .checked_sub(Duration::from_secs(secs))
                .unwrap()
        };
        state.idle_since = ago(5000);
        assert!(!state.idle_suspend_due(), "off by default");

        state.config.idle_suspend_secs = Some(600);
        state.idle_since = ago(599);
        assert!(!state.idle_suspend_due());
        // The screen locked itself in between, which restarts only the display timer.
        state.last_user_activity = Instant::now();
        state.idle_since = ago(601);
        assert!(state.idle_suspend_due());
        // The clock stands still while the machine sleeps: without a new start it would go
        // back to sleep right after waking up.
        assert!(!state.idle_suspend_due());

        state.idle_since = ago(601);
        state.touch_activity();
        assert!(!state.idle_suspend_due());
    }

    #[test]
    fn only_a_visible_video_keeps_the_screen_on() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = client.toplevel(&mut display, &mut state);
        let surface = toplevel - 2;
        let manager = client.bind(
            client.globals["zwp_idle_inhibit_manager_v1"],
            "zwp_idle_inhibit_manager_v1",
        );
        // create_inhibitor(id, surface)
        let inhibitor = client.new_id();
        let mut args = inhibitor.to_ne_bytes().to_vec();
        args.extend(surface.to_ne_bytes());
        client.send(wire_msg(manager, 1, &args));
        pump(&mut display, &mut state);
        let inhibited = |state: &mut VexelState| {
            let ours = state.has_active_idle_inhibitor();
            assert_eq!(state.idle_notifier_state.is_inhibited(), ours);
            ours
        };
        assert!(state.idle_notifier_state.is_inhibited());
        assert!(inhibited(&mut state));

        state.minimize_window(&window);
        assert!(!inhibited(&mut state));
        state.focus_window(&window, smithay::utils::SERIAL_COUNTER.next_serial());
        assert!(inhibited(&mut state));
        // Nor does the machine fall asleep during the film, or right after it.
        state.config.idle_suspend_secs = Some(600);
        state.idle_since = Instant::now()
            .checked_sub(Duration::from_secs(601))
            .unwrap();
        assert!(!state.idle_suspend_due());
        assert!(state.idle_since.elapsed() < Duration::from_secs(60));
        state.switch_desktop(2);
        assert!(!inhibited(&mut state));
        state.switch_desktop(1);
        assert!(inhibited(&mut state));

        // Locked while the video goes on: the screen turns off after 30 seconds.
        let ago = |secs| {
            Instant::now()
                .checked_sub(Duration::from_secs(secs))
                .unwrap()
        };
        state.last_user_activity = ago(31);
        state.check_idle_lock();
        assert!(!state.dpms_off, "not locked");
        state.session_lock = Some(ActiveSessionLock {
            surfaces: Default::default(),
            locker: None,
        });
        state.lock_respawned_at = Some(Instant::now());
        state.last_user_activity = ago(20);
        state.check_idle_lock();
        assert!(!state.dpms_off);
        state.last_user_activity = ago(31);
        state.check_idle_lock();
        assert!(state.dpms_off);
        assert!(!state.idle_notifier_state.is_inhibited());

        // The player crashes: programs waiting for idleness hear about it again.
        state.session_lock = None;
        assert!(inhibited(&mut state));
        drop(client);
        pump(&mut display, &mut state);
        state.check_idle_lock();
        assert!(!state.idle_notifier_state.is_inhibited());
    }

    #[test]
    fn a_program_that_is_slow_to_notice_a_monitor_going_away_stays_connected() {
        let (_ev, mut display, mut state) = make_test_state();
        let second = add_output(&mut state, "TEST-2", (1920, 1080));
        let global = second.create_global::<VexelState>(&state.display_handle);
        let mut client = WireClient::connect(&mut display, &mut state);
        client.events();
        state.remove_output(&second);
        state.retire_output_global(global);
        display.flush_clients().unwrap();
        // It hears of it (wl_registry.global_remove), its request was already under way.
        client.bind(client.globals["wl_output"], "wl_output");
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
        let events = client.events();
        assert!(events.contains(&(2, 1)));
        assert!(!events.contains(&(1, 0)), "wl_display.error");
        let mut late = WireClient::connect(&mut display, &mut state);
        late.events();
        assert!(!late.globals.contains_key("wl_output"));
    }

    #[test]
    fn capturing_a_monitor_that_is_gone_fails_instead_of_waiting() {
        let (_ev, mut display, mut state) = make_test_state();
        let second = add_output(&mut state, "TEST-2", (1920, 1080));
        second.create_global::<VexelState>(&state.display_handle);
        let mut client = WireClient::connect(&mut display, &mut state);
        let (toplevel, _) = client.toplevel(&mut display, &mut state);
        let output = client.bind(client.globals["wl_output"], "wl_output");
        let manager = client.bind(
            client.globals["zwlr_screencopy_manager_v1"],
            "zwlr_screencopy_manager_v1",
        );
        client.draw(&mut display, &mut state, toplevel - 2, (64, 64));
        let buffer = client.next_id - 1;
        // Only whether it is taken on matters here, not whether the buffer fits.
        let capture = |client: &mut WireClient, state: &mut VexelState, display: &mut _| {
            // capture_output(frame, overlay_cursor, output), then frame.copy(buffer)
            let frame = client.new_id();
            let mut args = frame.to_ne_bytes().to_vec();
            args.extend(0i32.to_ne_bytes());
            args.extend(output.to_ne_bytes());
            client.send(wire_msg(manager, 0, &args));
            client.send(wire_msg(frame, 0, &buffer.to_ne_bytes()));
            pump(display, state);
            // zwlr_screencopy_frame_v1.failed
            client.events().contains(&(frame, 3))
        };
        assert!(!capture(&mut client, &mut state, &mut display));
        assert_eq!(state.pending_screencopies.len(), 1);

        // The client still has its wl_output (lid closed, monitor unplugged).
        state.remove_output(&second);
        assert!(state.pending_screencopies.is_empty());
        assert!(capture(&mut client, &mut state, &mut display));
        assert!(state.pending_screencopies.is_empty());
    }

    #[test]
    fn a_window_can_be_shared_until_it_closes() {
        let (_ev, mut display, mut state) = make_test_state();
        let mut sharer = WireClient::connect(&mut display, &mut state);
        let mut app = WireClient::connect(&mut display, &mut state);
        let (toplevel, window) = app.toplevel(&mut display, &mut state);
        let (surface, xdg) = (toplevel - 2, toplevel - 1);
        // xdg_surface.set_window_geometry(x, y, width, height), then commit
        let resize = |app: &mut WireClient, state: &mut VexelState, display: &mut _, w: i32| {
            let args: Vec<u8> = [0, 0, w, 48].iter().flat_map(|v| v.to_ne_bytes()).collect();
            app.send(wire_msg(xdg, 3, &args));
            app.send(wire_msg(surface, 6, &[]));
            pump(display, state);
        };
        app.draw(&mut display, &mut state, surface, (64, 64));
        resize(&mut app, &mut state, &mut display, 64);

        // The list of windows announces it with a server-side id.
        sharer.events();
        let list = sharer.globals["ext_foreign_toplevel_list_v1"];
        sharer.bind(list, "ext_foreign_toplevel_list_v1");
        pump(&mut display, &mut state);
        const FIRST_SERVER_ID: u32 = 0xff00_0000;
        assert!(sharer.events().iter().any(|e| e.0 == FIRST_SERVER_ID));

        let sources = "ext_foreign_toplevel_image_capture_source_manager_v1";
        let sources = sharer.bind(sharer.globals[sources], sources);
        let manager = "ext_image_copy_capture_manager_v1";
        let manager = sharer.bind(sharer.globals[manager], manager);
        let ids = |v: &[u32]| -> Vec<u8> { v.iter().flat_map(|v| v.to_ne_bytes()).collect() };
        let source = sharer.new_id();
        sharer.send(wire_msg(sources, 0, &ids(&[source, FIRST_SERVER_ID])));
        let session = sharer.new_id();
        sharer.send(wire_msg(manager, 0, &ids(&[session, source, 0])));
        pump(&mut display, &mut state);
        // buffer_size, two formats, done
        let of_session = |events: Vec<(u32, u32)>| -> Vec<u32> {
            let of = events.into_iter().filter(|e| e.0 == session);
            of.map(|e| e.1).collect()
        };
        assert_eq!(of_session(sharer.events()), [0, 1, 1, 4]);
        assert_eq!(state.captures.len(), 1);

        // Another size is announced, the same one is not.
        resize(&mut app, &mut state, &mut display, 60);
        state.refresh_captures();
        state.refresh_captures();
        display.flush_clients().unwrap();
        assert_eq!(of_session(sharer.events()), [0, 1, 1, 4]);

        // Minimized windows can still be watched.
        state.minimize_window(&window);
        state.refresh_captures();
        assert_eq!(state.captures.len(), 1);

        // create_frame, attach_buffer, capture: waits for the renderer.
        let buffer = sharer.buffer((60, 48));
        let frame = sharer.new_id();
        sharer.send(wire_msg(session, 0, &ids(&[frame])));
        sharer.send(wire_msg(frame, 1, &ids(&[buffer])));
        sharer.send(wire_msg(frame, 3, &[]));
        pump(&mut display, &mut state);
        assert!(!sharer.events().contains(&(1, 0)), "wl_display.error");

        // Closing it ends the session and the frame somebody waits for.
        app.send(wire_msg(toplevel, 0, &[]));
        pump(&mut display, &mut state);
        state.refresh_captures();
        display.flush_clients().unwrap();
        let events = sharer.events();
        assert!(events.contains(&(session, 5)), "stopped");
        assert!(events.contains(&(frame, 4)), "failed");
        assert!(state.captures.is_empty());
    }

    #[test]
    fn removing_an_output_closes_its_layer_surfaces() {
        let (_ev, mut display, mut state) = make_test_state();
        let second = add_output(&mut state, "TEST-2", (1920, 1080));
        let first = state.primary_output().unwrap();
        let second_geo = state.space.output_geometry(&second).unwrap();

        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        // One panel per output, as the shell puts them up.
        state.pointer_location = (100.0, 100.0).into();
        let first_panel = client.panel(&mut display, &mut state);
        state.pointer_location = (second_geo.loc.x as f64 + 100.0, 100.0).into();
        let second_panel = client.panel(&mut display, &mut state);
        assert_eq!(layer_map_for_output(&first).len(), 1);
        assert_eq!(layer_map_for_output(&second).len(), 1);
        assert_eq!(
            state.usable_work_area_for(Some(&second)).size,
            Size::from((1920, 1040)),
            "the panel reserves its exclusive zone"
        );

        // The launcher of the second output has the keyboard and a divider is hovered
        // there when the monitor is unplugged.
        let panel_surface = layer_map_for_output(&second)
            .layers()
            .next()
            .unwrap()
            .wl_surface()
            .clone();
        let keyboard = state.seat.get_keyboard().unwrap();
        keyboard.set_focus(
            &mut state,
            Some(panel_surface.clone()),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
        state.snap_divider_hovered = Some("TEST-2".into());
        state.snap_preview = Some(("TEST-2".into(), SnapZone::Left));
        state.output_damage_gen.insert("TEST-2".into(), 7);
        client.events();

        state.remove_output(&second);
        display.flush_clients().unwrap();

        // `closed` (event 1) for the panel of that output, and only for that one.
        let events = client.events();
        assert!(events.contains(&(second_panel, 1)));
        assert!(!events.contains(&(first_panel, 1)));
        assert_eq!(state.outputs, vec![first.clone()]);
        assert!(state.space.output_geometry(&second).is_none());
        // Nothing is mapped on it any more and its exclusive zone is given back.
        assert_eq!(layer_map_for_output(&second).len(), 0);
        assert_eq!(
            layer_map_for_output(&second).non_exclusive_zone().size,
            Size::from((1920, 1080))
        );
        assert_eq!(layer_map_for_output(&first).len(), 1);
        assert!(state
            .list_layer_surface_infos()
            .iter()
            .all(|l| l.output == "TEST-1"));
        // The keyboard went to the window instead of staying on the dead surface.
        assert_ne!(keyboard.current_focus(), Some(panel_surface));
        assert_eq!(state.focused_window().as_ref(), Some(&window));
        assert_eq!(state.snap_divider_hovered, None);
        assert_eq!(state.snap_preview, None);
        assert!(!state.output_damage_gen.contains_key("TEST-2"));

        // The client destroys the closed surface afterwards: nothing left to trip over.
        client.send(wire_msg(second_panel, 7, &[]));
        pump(&mut display, &mut state);
        assert_eq!(state.focused_window().as_ref(), Some(&window));
    }

    #[test]
    fn recording_a_shortcut_ends_with_the_focus() {
        let (_event_loop, mut display, mut state) = make_test_state();
        let mut client = WireClient::connect(&mut display, &mut state);
        let (_, window) = client.toplevel(&mut display, &mut state);
        let surface = window.toplevel().unwrap().wl_surface().clone();
        let keyboard = state.seat.get_keyboard().unwrap();
        let focus = |state: &mut VexelState, target: Option<WlSurface>| {
            keyboard.set_focus(state, target, smithay::utils::SERIAL_COUNTER.next_serial())
        };
        let capture = |state: &mut VexelState, enabled| {
            state.handle_ipc_request(vexel_protocol::IpcRequest::new(
                1,
                vexel_protocol::IpcMethod::CaptureShortcuts { enabled },
            ));
        };
        focus(&mut state, Some(surface.clone()));
        assert!(state.shortcut_capture.is_none());
        capture(&mut state, true);
        assert_eq!(state.shortcut_capture, Some(surface.clone()));
        capture(&mut state, false);
        assert!(state.shortcut_capture.is_none());

        // Shortcuts work again as soon as the window has lost the keyboard, for good.
        capture(&mut state, true);
        assert!(state.is_recording_shortcut());
        focus(&mut state, None);
        assert!(!state.is_recording_shortcut());
        focus(&mut state, Some(surface.clone()));
        assert!(!state.is_recording_shortcut());
        let (_, other) = client.toplevel(&mut display, &mut state);
        focus(&mut state, Some(surface.clone()));
        capture(&mut state, true);
        focus(
            &mut state,
            Some(other.toplevel().unwrap().wl_surface().clone()),
        );
        focus(&mut state, Some(surface));
        assert!(!state.is_recording_shortcut());
    }

    #[test]
    fn new_wayland_protocols_initialize_cleanly() {
        let (_event_loop, _display, mut state) = make_test_state();
        // Idle notify + activity touch must work without panicking
        state.touch_activity();
        // Toplevel drag finish with no active drag is a safe no-op
        state.finish_toplevel_drag();
        assert!(state.active_toplevel_drag.is_none());
        // Foreign toplevel list accepts creating and closing handles cleanly
        let handle = state
            .foreign_toplevel_list
            .new_toplevel::<VexelState>("Test", "org.vexel.test");
        handle.send_title("Updated");
        handle.send_done();
        handle.send_closed();
    }
}
