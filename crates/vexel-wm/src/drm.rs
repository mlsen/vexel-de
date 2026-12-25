use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode,
        },
        egl::{EGLContext, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{gles::GlesRenderer, ImportDma},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{self, UdevBackend, UdevEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode as OutputMode, Output, OutputModeSource, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        drm::{
            control::{
                connector, crtc, Device as ControlDevice, Mode as DrmMode, ModeFlags, ModeTypeFlags,
            },
            Device as BasicDrmDevice,
        },
        input::Libinput,
        rustix::fs::OFlags,
        wayland_protocols::wp::{
            linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
            presentation_time::server::wp_presentation_feedback,
        },
        wayland_server::backend::GlobalId,
    },
    utils::{Clock, DeviceFd, Monotonic, Physical, Rectangle, Scale, Size, Transform},
    wayland::{dmabuf::DmabufFeedbackBuilder, presentation::Refresh},
};
use tracing::{error, info, warn};

use crate::cursors::CursorAtlas;
use crate::decorations::{
    capture_missing_alt_tab_thumbs, fulfill_pending_window_thumb, VexelRenderElement,
};
use crate::image_capture::fulfill_image_captures;
use crate::input::{process_input_event, release_all_pressed_keys};
use crate::night_light::NightLightTint;
use crate::screencopy::{buffer_transform, fulfill_screencopies_offscreen};
use crate::state::{build_gamma_lut, kelvin_to_rgb_gains, VexelState};
use crate::winit::collect_output_elements;
use vexel_protocol::NightLightMethod;

type VexelDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

struct DrmOutputSurface {
    connector: connector::Handle,
    crtc: crtc::Handle,
    current_drm_mode: DrmMode,
    output: Output,
    /// None while the output is not part of the desktop (built-in panel, lid closed).
    global: Option<GlobalId>,
    compositor: VexelDrmCompositor,
    phys_size: Size<i32, Physical>,
    last_scale: f64,
    force_full_frames: u8,
    last_damage_gen: u64,
    last_rendered_gen: u64,
    last_full_redraw: Instant,
    last_frame_sent_gen: u64,
    last_frame_sent: Instant,
    last_mode_poll: Instant,
    last_vrr_active: bool,
    vrr_capable: bool,
    dpms_powered_off: bool,
    waiting_vblank: bool,
    last_queue: Instant,
    presentation_feedback: Option<smithay::desktop::utils::OutputPresentationFeedback>,
    /// The CRTC took the Night Light gamma LUT; when false the renderer tints instead.
    gamma_hw: bool,
    night_tint: NightLightTint,
}

fn connector_is_vrr_capable(drm: &DrmDevice, conn: connector::Handle) -> bool {
    let Ok(props) = drm.get_properties(conn) else {
        return false;
    };
    for (&prop_handle, &val) in props.iter() {
        if let Ok(info) = drm.get_property(prop_handle) {
            if info.name().to_str() == Ok("vrr_capable") {
                return val != 0;
            }
        }
    }
    false
}

fn apply_connector_dpms(drm: &DrmDevice, conn: connector::Handle, power_off: bool) {
    // DRM_MODE_DPMS_ON = 0, DRM_MODE_DPMS_OFF = 3
    let target = if power_off { 3u64 } else { 0u64 };
    let Ok(props) = drm.get_properties(conn) else {
        return;
    };
    for (&prop_handle, _) in props.iter() {
        if let Ok(info) = drm.get_property(prop_handle) {
            if info.name().to_str() == Ok("DPMS") {
                if let Err(err) = drm.set_property(conn, prop_handle, target) {
                    warn!(connector = ?conn, power_off, error = %err, "failed to set DRM DPMS property");
                }
                return;
            }
        }
    }
}

fn take_output_presentation_feedback(
    state: &VexelState,
    output: &Output,
) -> smithay::desktop::utils::OutputPresentationFeedback {
    let mut feedback = smithay::desktop::utils::OutputPresentationFeedback::new(output);
    let out_geo = state.space.output_geometry(output);
    let multi = state.outputs.len() > 1;
    state.space.elements().for_each(|window| {
        if !state.window_is_visible(window) {
            return;
        }
        if multi {
            if let (Some(og), Some(wloc)) = (out_geo, state.space.element_location(window)) {
                let wgeo = Rectangle::new(wloc, window.geometry().size);
                if !og.overlaps(wgeo) {
                    return;
                }
            }
        }
        window.take_presentation_feedback(
            &mut feedback,
            |_, _| None,
            |_, _| wp_presentation_feedback::Kind::Vsync,
        );
    });
    feedback
}

/// Programs the Night Light gamma LUT; returns false when the CRTC has none or refuses it,
/// so the renderer has to tint the frame instead (see `night_light`).
fn apply_crtc_gamma(drm: &DrmDevice, crtc: crtc::Handle, enabled: bool, temp_k: u32) -> bool {
    let Ok(info) = drm.get_crtc(crtc) else {
        return false;
    };
    let len = info.gamma_length() as usize;
    if len < 2 {
        return false;
    }
    let (r, g, b) = build_gamma_lut(len, enabled, temp_k);
    if let Err(err) = drm.set_gamma(crtc, &r, &g, &b) {
        warn!(crtc = ?crtc, error = %err, "failed to apply DRM CRTC gamma LUT");
        return false;
    }
    true
}

fn apply_crtc_vrr(drm: &DrmDevice, crtc: crtc::Handle, enable: bool) {
    let Ok(props) = drm.get_properties(crtc) else {
        return;
    };
    for (&prop_handle, _) in props.iter() {
        let Ok(info) = drm.get_property(prop_handle) else {
            continue;
        };
        if info.name().to_str() == Ok("VRR_ENABLED") {
            if let Err(err) = drm.set_property(crtc, prop_handle, u64::from(enable)) {
                warn!(crtc = ?crtc, enable, error = %err, "failed to set DRM VRR_ENABLED property");
            }
            return;
        }
    }
}

/// Frame-callback throttle for windows that are minimized or on another virtual desktop.
pub(crate) const HIDDEN_FRAME_THROTTLE: Duration = Duration::from_secs(1);

/// Frame callbacks for the session-lock surface on `output`. Lock clients that pace their
/// redraws with `wl_surface.frame` (swaylock does) would otherwise freeze after one frame.
pub(crate) fn send_lock_surface_frames(state: &VexelState, output: &Output, elapsed: Duration) {
    let Some(lock) = state.session_lock.as_ref() else {
        return;
    };
    if let Some(lock_surface) = lock.surfaces.get(&output.name()) {
        smithay::desktop::utils::send_frames_surface_tree(
            lock_surface.wl_surface(),
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }
}

/// Frame callbacks for what is being dragged, from the monitor the pointer is on.
pub(crate) fn send_dnd_icon_frames(state: &VexelState, output: &Output, elapsed: Duration) {
    if state.session_lock.is_some()
        || state.output_at(state.pointer_location).as_ref() != Some(output)
    {
        return;
    }
    if let Some((surface, _)) = state.dnd_icon_at() {
        smithay::desktop::utils::send_frames_surface_tree(
            surface,
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }
}

fn send_output_frames(state: &VexelState, output: &Output, elapsed: Duration) {
    send_lock_surface_frames(state, output, elapsed);
    send_dnd_icon_frames(state, output, elapsed);
    let out_geo = state.space.output_geometry(output);
    let multi = state.outputs.len() > 1;
    // Under the session lock no window is drawn: pace them like hidden ones.
    let locked = state.session_lock.is_some();
    state.space.elements().for_each(|window| {
        if locked || !state.window_is_visible(window) {
            // Minimized / other-desktop windows: no scan-out output, throttled to ~1 Hz so
            // clients blocking on frame callbacks (games, video players) still make progress.
            window.send_frame(output, elapsed, Some(HIDDEN_FRAME_THROTTLE), |_, _| None);
            return;
        }
        if multi {
            if let (Some(og), Some(wloc)) = (out_geo, state.space.element_location(window)) {
                let wgeo = Rectangle::new(wloc, window.geometry().size);
                if !og.overlaps(wgeo) {
                    return;
                }
            }
        }
        window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    });
    let map = layer_map_for_output(output);
    for layer in map.layers() {
        layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
}

fn parse_preferred_mode_env() -> Option<(u16, u16)> {
    let raw = std::env::var("VEXEL_DRM_MODE").ok()?;
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Find the connector mode matching a configured `"WxH[@Hz]"` string: same size,
/// closest refresh rate (highest if none was given), progressive modes preferred.
fn match_configured_drm_mode(modes: &[DrmMode], wanted: &str) -> Option<DrmMode> {
    let (w, h, refresh) = vexel_protocol::output_profiles::parse_output_mode(wanted)?;
    let same_size = modes
        .iter()
        .copied()
        .filter(|m| m.size() == (w as u16, h as u16));
    match refresh {
        Some(hz) => same_size.min_by_key(|m| {
            (
                m.flags().contains(ModeFlags::INTERLACE),
                (mode_refresh_mhz(m) - hz).abs(),
            )
        }),
        None => same_size.max_by_key(|m| {
            (
                !m.flags().contains(ModeFlags::INTERLACE),
                mode_refresh_mhz(m),
            )
        }),
    }
}

/// Mode configured for `output_name` (explicit `vexel.kdl` entry or matching monitor
/// profile), if the connector offers it.
fn configured_drm_mode(
    state: &VexelState,
    output_name: &str,
    modes: &[DrmMode],
) -> Option<DrmMode> {
    let wanted = state.config.outputs.get(output_name)?.mode.as_deref()?;
    match_configured_drm_mode(modes, wanted)
}

fn mode_refresh_mhz(mode: &DrmMode) -> i32 {
    let htotal = mode.hsync().2 as u64;
    let vtotal = mode.vsync().2 as u64;
    let clock_khz = mode.clock() as u64;
    if htotal > 0 && vtotal > 0 && clock_khz > 0 {
        let mhz = (clock_khz * 1_000_000) / (htotal * vtotal);
        if (24_000..=1_000_000).contains(&mhz) {
            return mhz as i32;
        }
    }
    ((mode.vrefresh() as i32) * 1000).max(24_000)
}

/// Picks the best DRM mode for a connector:
/// 1. Prefers non-interlaced progressive modes over interlaced modes.
/// 2. If `VEXEL_DRM_MODE=WxH` matches, picks the highest refresh rate at that resolution.
/// 3. Otherwise finds the connector's PREFERRED resolution (or first mode) and picks the
///    highest refresh rate available at that exact native resolution (so 144/165/240Hz
///    monitors whose EDID marks 60Hz as PREFERRED still run at full refresh rate!).
fn pick_best_drm_mode(modes: &[DrmMode], preferred_env: Option<(u16, u16)>) -> Option<DrmMode> {
    if modes.is_empty() {
        return None;
    }
    let progressive: Vec<DrmMode> = modes
        .iter()
        .copied()
        .filter(|m| !m.flags().contains(ModeFlags::INTERLACE))
        .collect();
    let pool: &[DrmMode] = if progressive.is_empty() {
        modes
    } else {
        &progressive
    };
    if let Some((ew, eh)) = preferred_env {
        if let Some(&m) = pool
            .iter()
            .filter(|m| m.size() == (ew, eh))
            .max_by_key(|m| mode_refresh_mhz(m))
        {
            return Some(m);
        }
    }
    let preferred = pool
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| pool.first())?;
    let target_size = preferred.size();
    pool.iter()
        .filter(|m| m.size() == target_size)
        .max_by_key(|m| mode_refresh_mhz(m))
        .copied()
        .or(Some(*preferred))
}

fn is_virtual_drm_driver(driver: &str) -> bool {
    matches!(
        driver.to_ascii_lowercase().as_str(),
        "bochs-drm"
            | "bochs"
            | "virtio_gpu"
            | "virtio-gpu"
            | "qxl"
            | "vmwgfx"
            | "simpledrm"
            | "vkms"
            | "cirrus"
    )
}

/// Legacy/dumb-VRAM virtual drivers where partial damage / FB_DAMAGE_CLIPS can leave trails.
/// `virtio_gpu` supports clean partial damage with `FrameFlags::empty()` + `sync.wait()`,
/// keeping 4K software rendering at silky 60 FPS instead of redrawing 9M pixels per mouse move!
fn needs_full_redraw_driver(driver: &str) -> bool {
    matches!(
        driver.to_ascii_lowercase().as_str(),
        "bochs-drm" | "bochs" | "simpledrm" | "cirrus"
    )
}

fn gpu_has_connected_display(gpu_path: &std::path::Path) -> bool {
    let Some(card_name) = gpu_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let prefix = format!("{card_name}-");
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(&prefix) {
            continue;
        }
        if let Ok(status) = std::fs::read_to_string(entry.path().join("status")) {
            if status.trim() == "connected" {
                return true;
            }
        }
    }
    false
}

fn find_drm_gpu(seat_name: &str) -> Result<PathBuf, String> {
    if let Ok(explicit) = std::env::var("VEXEL_DRM_DEVICE") {
        let p = PathBuf::from(explicit.trim());
        if p.exists() {
            info!(gpu = %p.display(), "using explicit VEXEL_DRM_DEVICE");
            return Ok(p);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(Some(primary)) = udev::primary_gpu(seat_name) {
        candidates.push(primary);
    }
    if let Ok(gpus) = udev::all_gpus(seat_name) {
        for g in gpus {
            if !candidates.contains(&g) {
                candidates.push(g);
            }
        }
    }
    // Prefer a GPU that actually has a physically connected display (crucial for hybrid laptops & dual-GPU desktops)
    if let Some(connected) = candidates.iter().find(|p| gpu_has_connected_display(p)) {
        return Ok(connected.clone());
    }
    if let Some(first) = candidates.into_iter().next() {
        return Ok(first);
    }
    let fallback = PathBuf::from("/dev/dri/card0");
    if fallback.exists() {
        return Ok(fallback);
    }
    Err("no DRM GPU device found under /dev/dri".to_string())
}

fn parse_virtual_host_dpi_hint() -> Option<f64> {
    if let Ok(raw) = std::env::var("VEXEL_HOST_DPI") {
        if let Ok(v) = raw.trim().parse::<f64>() {
            if (72.0..=384.0).contains(&v) {
                return Some(v);
            }
        }
    }
    let sku = std::fs::read_to_string("/sys/class/dmi/id/product_sku").ok()?;
    parse_dpi_from_dmi_sku(&sku)
}

fn parse_dpi_from_dmi_sku(sku: &str) -> Option<f64> {
    for token in sku.split_whitespace() {
        if let Some(val) = token.strip_prefix("vexel-dpi:") {
            if let Ok(v) = val.trim().parse::<f64>() {
                if (72.0..=384.0).contains(&v) {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn compute_physical_dpi(
    width_px: u16,
    height_px: u16,
    phys_w_mm: u32,
    phys_h_mm: u32,
) -> Option<f64> {
    if phys_w_mm == 0 {
        return None;
    }
    // Reject common bogus aspect-ratio-only EDID stubs (e.g. 160x90mm / 160x100mm for 16:9 / 16:10 TVs)
    if width_px >= 1920 && phys_w_mm <= 160 && phys_h_mm <= 100 {
        return None;
    }
    let dpi_x = (width_px as f64) / (phys_w_mm as f64 / 25.4);
    let dpi = if phys_h_mm > 0 {
        let dpi_y = (height_px as f64) / (phys_h_mm as f64 / 25.4);
        if (dpi_x - dpi_y).abs() / dpi_x.max(1.0) < 0.15 {
            (dpi_x + dpi_y) * 0.5
        } else {
            dpi_x
        }
    } else {
        dpi_x
    };
    (70.0..=400.0).contains(&dpi).then_some(dpi)
}

fn dpi_to_recommended_scale(dpi: f64, width_px: u16, height_px: u16) -> f64 {
    // Standard desktop panels (< 120 DPI: 24" 1080p = 92 DPI, 27" 1440p = 109 DPI) stay sharp 1.0x
    if dpi < 120.0 {
        return 1.0;
    }
    // Target standard 96 DPI (Windows/GNOME/KDE/CSS baseline) while keeping >= 1152x720 logical pixels
    let raw = dpi / 96.0;
    let max_by_viewport = (width_px as f64 / 1152.0)
        .min(height_px as f64 / 720.0)
        .max(1.0);
    let capped = raw.min(max_by_viewport);
    let snapped = (capped * 4.0).round() / 4.0;
    snapped.clamp(1.25, 2.75)
}

fn resolution_fallback_scale(width_px: u16, height_px: u16, fallback_scale: f64) -> f64 {
    if width_px >= 4400 || height_px >= 2600 {
        2.25
    } else if width_px >= 3200 || height_px >= 1900 {
        1.75
    } else if width_px >= 2500 && height_px >= 1500 {
        1.5
    } else {
        fallback_scale.clamp(0.5, 3.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn recommend_output_scale(
    conn_name: &str,
    width_px: u16,
    height_px: u16,
    phys_w_mm: u32,
    phys_h_mm: u32,
    is_virtual_drm: bool,
    virtual_host_dpi: Option<f64>,
    output_scales: &HashMap<String, f32>,
    fallback_scale: f64,
    cli_override: bool,
) -> (f64, Option<f64>) {
    let measured_dpi = if is_virtual_drm {
        virtual_host_dpi
    } else {
        compute_physical_dpi(width_px, height_px, phys_w_mm, phys_h_mm)
    };

    if cli_override {
        return (fallback_scale.clamp(0.5, 3.0), measured_dpi);
    }

    if let Some(&configured) = output_scales.get(conn_name) {
        return ((configured as f64).clamp(0.5, 3.0), measured_dpi);
    }

    // Auto-DPI scaling (note: VexelConfig::default().ui_scale is Some(1.15) and default vexel.kdl
    // sets `scale 1.25`, so `fallback_scale` must only be used when no DPI/HiDPI signal exists):
    // - Physical monitors: real EDID dimensions against standard 96 DPI baseline
    // - Virtual GPUs (QEMU/KVM): ignore QEMU's synthetic 100-DPI EDID; prefer host DPI hint
    //   (`-smbios type=1,sku=vexel-dpi:<DPI>`) or fall back to resolution-based HiDPI heuristic.
    if let Some(d) = measured_dpi {
        return (dpi_to_recommended_scale(d, width_px, height_px), Some(d));
    }

    (
        resolution_fallback_scale(width_px, height_px, fallback_scale),
        None,
    )
}

pub fn run_drm_backend(
    event_loop: &mut EventLoop<'static, VexelState>,
    state: &mut VexelState,
    cli_scale_override: bool,
) -> Result<(), String> {
    let (mut session, session_notifier) = LibSeatSession::new().map_err(|e| {
        format!("failed to open libseat session (are you on a TTY with logind/seatd?): {e}")
    })?;

    let seat_name = session.seat();
    info!(seat = %seat_name, "opened libseat session");

    let gpu_path = find_drm_gpu(&seat_name)?;
    info!(gpu = %gpu_path.display(), "selected DRM GPU");

    let fd = session
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|e| format!("failed to open DRM device {}: {e}", gpu_path.display()))?;

    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (mut drm, drm_notifier) = DrmDevice::new(drm_fd.clone(), true)
        .map_err(|e| format!("failed to initialize DrmDevice: {e}"))?;

    let driver_name = drm
        .get_driver()
        .map(|d| d.name().to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_string());
    let is_virtual_drm = is_virtual_drm_driver(&driver_name);
    let virtual_host_dpi = if is_virtual_drm {
        parse_virtual_host_dpi_hint()
    } else {
        None
    };
    let force_hw_cursors = std::env::var("VEXEL_HW_CURSORS").as_deref() == Ok("1");
    let no_hw_cursors = (!force_hw_cursors && is_virtual_drm)
        || std::env::var("WLR_NO_HARDWARE_CURSORS").as_deref() == Ok("1")
        || std::env::var("VEXEL_NO_HW_CURSORS").as_deref() == Ok("1");
    let force_full_redraw = needs_full_redraw_driver(&driver_name)
        || std::env::var("VEXEL_DRM_FULL_REDRAW").as_deref() == Ok("1");
    let frame_flags = if no_hw_cursors {
        FrameFlags::empty()
    } else {
        FrameFlags::DEFAULT
    };
    info!(
        driver = %driver_name,
        is_virtual_drm,
        no_hw_cursors,
        force_full_redraw,
        "initialized DRM device"
    );

    let gbm =
        GbmDevice::new(drm_fd.clone()).map_err(|e| format!("failed to create GbmDevice: {e}"))?;

    let egl_display = unsafe { EGLDisplay::new(gbm.clone()) }
        .map_err(|e| format!("failed to initialize EGLDisplay on GBM: {e}"))?;
    let egl_context =
        EGLContext::new(&egl_display).map_err(|e| format!("failed to create EGLContext: {e}"))?;
    let mut renderer = unsafe { GlesRenderer::new(egl_context) }
        .map_err(|e| format!("failed to create GlesRenderer: {e}"))?;

    // Advertise zwp-linux-dmabuf-v1 for zero-copy hardware-accelerated GPU clients (Firefox, mpv, games, VirGL)
    // Include a SCANOUT preference tranche so fullscreen games/video allocate direct-scanout-compatible buffers.
    {
        let dmabuf_formats = renderer.dmabuf_formats();
        let format_count = dmabuf_formats.iter().count();
        state.supported_dmabuf_formats = dmabuf_formats.iter().copied().collect();
        let feedback = DrmNode::from_path(&gpu_path).ok().and_then(|node| {
            let primary_dev = node.dev_id();
            let render_dev = node
                .node_with_type(smithay::backend::drm::NodeType::Render)
                .and_then(|r| r.ok())
                .map(|n| n.dev_id())
                .unwrap_or(primary_dev);
            DmabufFeedbackBuilder::new(render_dev, dmabuf_formats.clone())
                .add_preference_tranche(
                    primary_dev,
                    Some(TrancheFlags::Scanout),
                    dmabuf_formats.clone(),
                )
                .build()
                .ok()
        });
        let dmabuf_global = if let Some(fb) = feedback {
            state
                .dmabuf_state
                .create_global_with_default_feedback::<VexelState>(&state.display_handle, &fb)
        } else {
            state
                .dmabuf_state
                .create_global::<VexelState>(&state.display_handle, dmabuf_formats)
        };
        state.dmabuf_global = Some(dmabuf_global);
        info!(
            formats = format_count,
            "advertised zwp-linux-dmabuf-v1 global with SCANOUT tranche (DRM/GBM)"
        );
    }

    // Advertise linux-drm-syncobj-v1 (Explicit Sync) whenever the kernel DRM device supports syncobj eventfd
    if smithay::wayland::drm_syncobj::supports_syncobj_eventfd(drm.device_fd()) {
        state.drm_syncobj_state = Some(smithay::wayland::drm_syncobj::DrmSyncobjState::new::<
            VexelState,
        >(&state.display_handle, drm.device_fd().clone()));
        info!("advertised wp-linux-drm-syncobj-v1 (Explicit Sync)");
    }

    // Set up libinput for keyboard & mouse (both relative & QEMU tablet absolute!)
    let mut libinput_ctx =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput_ctx
        .udev_assign_seat(&seat_name)
        .map_err(|_| format!("failed to assign libinput seat {seat_name}"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_ctx.clone());

    let loop_handle = event_loop.handle();
    loop_handle
        .insert_source(libinput_backend, |mut event, _, state| {
            match &mut event {
                InputEvent::DeviceAdded { device } => {
                    VexelState::apply_pointer_config_to_device(&state.config.input.pointer, device);
                    state.libinput_devices.push(device.clone());
                }
                InputEvent::DeviceRemoved { device } => {
                    state.libinput_devices.retain(|d| d != device);
                }
                _ => {}
            }
            process_input_event(state, event);
        })
        .map_err(|e| format!("failed to register libinput source: {e}"))?;

    let session_active = Rc::new(Cell::new(true));
    let session_active_cb = session_active.clone();
    let session_paused = Rc::new(Cell::new(false));
    let session_paused_cb = session_paused.clone();
    let session_resumed = Rc::new(Cell::new(false));
    let session_resumed_cb = session_resumed.clone();
    let mut libinput_for_session = libinput_ctx.clone();
    loop_handle
        .insert_source(session_notifier, move |event, _, state| match event {
            SessionEvent::PauseSession => {
                info!("session paused (VT switch)");
                release_all_pressed_keys(state);
                libinput_for_session.suspend();
                session_active_cb.set(false);
                session_paused_cb.set(true);
            }
            SessionEvent::ActivateSession => {
                info!("session resumed (VT switch)");
                if let Err(err) = libinput_for_session.resume() {
                    warn!(error = ?err, "failed to resume libinput");
                }
                session_active_cb.set(true);
                session_resumed_cb.set(true);
                state.mark_dirty();
            }
        })
        .map_err(|e| format!("failed to register session notifier: {e}"))?;

    // Listen for DRM udev hotplug events (e.g. QEMU live window resize) instead of
    // synchronously force-probing DRM connectors every 350ms in the render loop.
    let hotplug_pending = Rc::new(Cell::new(false));
    let mut udev_hotplug_active = false;
    match UdevBackend::new(&seat_name) {
        Ok(udev_backend) => {
            let hp_cb = hotplug_pending.clone();
            if let Err(err) = loop_handle.insert_source(udev_backend, move |event, _, _| {
                if matches!(
                    event,
                    UdevEvent::Changed { .. } | UdevEvent::Added { .. } | UdevEvent::Removed { .. }
                ) {
                    hp_cb.set(true);
                }
            }) {
                warn!(error = %err, "failed to register udev hotplug source");
            } else {
                udev_hotplug_active = true;
            }
        }
        Err(err) => {
            warn!(error = %err, "failed to initialize UdevBackend for DRM hotplug");
        }
    }

    // Scan connected monitors and build one DrmCompositor + Output per monitor
    let res_handles = drm
        .resource_handles()
        .map_err(|e| format!("failed to query DRM resources: {e}"))?;

    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    let color_formats = [Fourcc::Xrgb8888, Fourcc::Argb8888];
    let initial_scale = state.output_scale_f64();

    let mut used_crtcs: HashSet<crtc::Handle> = HashSet::new();
    let mut surfaces: Vec<DrmOutputSurface> = Vec::new();

    let preferred_env_mode = parse_preferred_mode_env();

    for &conn_handle in res_handles.connectors() {
        let Ok(conn_info) = drm.get_connector(conn_handle, true) else {
            continue;
        };
        if conn_info.state() != connector::State::Connected {
            continue;
        }
        let Some(drm_mode) = pick_best_drm_mode(conn_info.modes(), preferred_env_mode) else {
            continue;
        };

        // Pick first available compatible CRTC
        let mut chosen_crtc = None;
        for &enc_handle in conn_info.encoders() {
            if let Ok(enc_info) = drm.get_encoder(enc_handle) {
                for crtc_handle in res_handles.filter_crtcs(enc_info.possible_crtcs()) {
                    if !used_crtcs.contains(&crtc_handle) {
                        chosen_crtc = Some(crtc_handle);
                        break;
                    }
                }
            }
            if chosen_crtc.is_some() {
                break;
            }
        }

        let Some(crtc_handle) = chosen_crtc else {
            warn!(connector = ?conn_handle, "no free CRTC for connected monitor");
            continue;
        };

        let drm_surface = match drm.create_surface(crtc_handle, drm_mode, &[conn_handle]) {
            Ok(s) => s,
            Err(err) => {
                warn!(connector = ?conn_handle, error = %err, "failed to create DrmSurface");
                continue;
            }
        };

        let conn_name = format!("{:?}-{}", conn_info.interface(), conn_info.interface_id());
        let (phys_w, phys_h) = conn_info.size().unwrap_or((0, 0));
        let (w, h) = drm_mode.size();
        let refresh = mode_refresh_mhz(&drm_mode);

        let output = Output::new(
            conn_name.clone(),
            PhysicalProperties {
                size: (phys_w as i32, phys_h as i32).into(),
                subpixel: Subpixel::Unknown,
                make: "VEXEL".into(),
                model: conn_name.clone(),
            },
        );
        let global = output.create_global::<VexelState>(&state.display_handle);
        let out_mode = OutputMode {
            size: (w as i32, h as i32).into(),
            refresh: refresh.max(24_000),
        };
        let (out_scale, out_dpi) = recommend_output_scale(
            &conn_name,
            w,
            h,
            phys_w,
            phys_h,
            is_virtual_drm,
            virtual_host_dpi,
            &state.config.output_scales,
            initial_scale,
            cli_scale_override,
        );
        if surfaces.is_empty() {
            state.theme.typography.ui_scale = out_scale as f32;
        }
        output.change_current_state(
            Some(out_mode),
            Some(Transform::Normal),
            Some(smithay::output::Scale::Fractional(out_scale)),
            Some((0, 0).into()),
        );
        output.set_preferred(out_mode);

        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), None);

        let cursor_gbm = if no_hw_cursors {
            None
        } else {
            Some(gbm.clone())
        };
        let compositor = match DrmCompositor::new(
            &output,
            drm_surface,
            None,
            allocator,
            exporter,
            color_formats,
            render_formats.clone(),
            drm.cursor_size(),
            cursor_gbm,
        ) {
            Ok(c) => c,
            Err(err) => {
                error!(output = %conn_name, error = %err, "failed to create DrmCompositor");
                state.display_handle.remove_global::<VexelState>(global);
                continue;
            }
        };
        used_crtcs.insert(crtc_handle);

        info!(
            output = %conn_name,
            width = w,
            height = h,
            phys_mm = ?(phys_w, phys_h),
            dpi = ?out_dpi.map(|d| d.round() as u32),
            scale = out_scale,
            refresh_hz = drm_mode.vrefresh(),
            "initialized DRM/KMS output"
        );

        let vrr_capable = connector_is_vrr_capable(&drm, conn_handle);
        state.outputs.push(output.clone());
        surfaces.push(DrmOutputSurface {
            connector: conn_handle,
            crtc: crtc_handle,
            current_drm_mode: drm_mode,
            output,
            global: Some(global),
            compositor,
            phys_size: (w as i32, h as i32).into(),
            last_scale: out_scale,
            force_full_frames: 0,
            last_damage_gen: 0,
            last_rendered_gen: 0,
            last_full_redraw: Instant::now(),
            last_frame_sent_gen: 0,
            last_frame_sent: Instant::now(),
            last_mode_poll: Instant::now(),
            last_vrr_active: false,
            vrr_capable,
            dpms_powered_off: false,
            waiting_vblank: false,
            last_queue: Instant::now(),
            presentation_feedback: None,
            gamma_hw: true,
            night_tint: NightLightTint::default(),
        });
    }

    if surfaces.is_empty() {
        return Err("no usable connected DRM displays found".to_string());
    }

    if !state.apply_matching_output_profile() {
        state.relayout_outputs();
    }
    let primary_geo = state.output_geometry_or_default(state.primary_output().as_ref());
    state.pointer_location = (
        primary_geo.size.w as f64 * 0.5,
        primary_geo.size.h as f64 * 0.5,
    )
        .into();

    // Track VBlank completions & DRM errors per CRTC via shared map updated by drm_notifier
    let vblank_done: Rc<RefCell<HashMap<crtc::Handle, bool>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let vblank_cb = vblank_done.clone();
    let drm_error_seen = Rc::new(Cell::new(false));
    let drm_error_cb = drm_error_seen.clone();
    let mono_clock: Clock<Monotonic> = Clock::new();
    loop_handle
        .insert_source(drm_notifier, move |event, _, _state| match event {
            DrmEvent::VBlank(crtc) => {
                vblank_cb.borrow_mut().insert(crtc, true);
            }
            DrmEvent::Error(err) => {
                error!(error = %err, "DRM event error");
                drm_error_cb.set(true);
            }
        })
        .map_err(|e| format!("failed to register DRM notifier: {e}"))?;

    std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);
    state.spawn_shell_if_enabled();

    let mut cursor_atlas = CursorAtlas::new();
    info!(
        outputs = surfaces.len(),
        wayland_display = %state.socket_name,
        "vexel-wm DRM/KMS backend running"
    );

    while !state.should_exit {
        // Drain pending Wayland, libinput, DRM VBlank & IPC events BEFORE rendering (0ms extra latency!)
        // Stop early as soon as a pass produces no new damage or VBlank completions to avoid
        // spinning 8x epoll_wait/flush_clients on every 1000Hz mouse packet.
        for pass in 0..4 {
            let gen_before = state.damage_generation;
            let _ = state.display_handle.flush_clients();
            if let Err(err) = event_loop.dispatch(Some(Duration::ZERO), state) {
                error!(error = %err, "calloop dispatch error");
                return Ok(());
            }
            let _ = state.display_handle.flush_clients();
            if state.should_exit {
                return Ok(());
            }
            if state.damage_generation == gen_before
                && (pass > 0 || vblank_done.borrow().is_empty())
            {
                break;
            }
        }

        // Process VBlank completions right after draining DRM events and pace client frame callbacks to VBlank!
        let elapsed_now = state.start_time.elapsed();
        let had_drm_err = drm_error_seen.replace(false);
        {
            let mut done = vblank_done.borrow_mut();
            for s in &mut surfaces {
                if done.remove(&s.crtc).unwrap_or(false) || (had_drm_err && s.waiting_vblank) {
                    if let Err(err) = s.compositor.frame_submitted() {
                        warn!(output = %s.output.name(), error = %err, "frame_submitted failed");
                    }
                    s.waiting_vblank = false;
                    if let Some(mut fb) = s.presentation_feedback.take() {
                        let refresh_ns = s
                            .output
                            .current_mode()
                            .map(|m| 1_000_000_000_000u64 / (m.refresh.max(1) as u64))
                            .unwrap_or(16_666_666);
                        let refresh = if s.last_vrr_active {
                            Refresh::Variable(Duration::from_nanos(refresh_ns))
                        } else {
                            Refresh::Fixed(Duration::from_nanos(refresh_ns))
                        };
                        fb.presented::<_, Monotonic>(
                            mono_clock.now(),
                            refresh,
                            0,
                            wp_presentation_feedback::Kind::Vsync
                                | wp_presentation_feedback::Kind::HwClock
                                | wp_presentation_feedback::Kind::HwCompletion,
                        );
                    }
                    send_output_frames(state, &s.output, elapsed_now);
                    s.last_frame_sent_gen = state.output_damage_generation(&s.output.name());
                    s.last_frame_sent = Instant::now();
                }
            }
        }

        // Process queued Ctrl+Alt+F1..F12 VT switch on bare-metal DRM/KMS
        if let Some(vt) = state.pending_vt_switch.take() {
            if let Err(err) = session.change_vt(vt) {
                warn!(vt, error = %err, "failed to switch VT");
            }
        }

        // Pause DRM cleanly when switching away to another VT (or before system suspend)
        if session_paused.replace(false) {
            drm.pause();
            vblank_done.borrow_mut().clear();
            for s in &mut surfaces {
                s.waiting_vblank = false;
                s.presentation_feedback = None;
            }
        }

        // Recover KMS state after VT switch back or system resume
        if session_resumed.replace(false) {
            if let Err(err) = drm.activate(true) {
                warn!(error = %err, "DRM activate failed on session resume");
            }
            for s in &mut surfaces {
                if let Err(err) = s.compositor.reset_state() {
                    warn!(output = %s.output.name(), error = %err, "DRM reset_state failed on resume");
                }
                s.compositor.reset_buffer_ages();
                s.force_full_frames = 4;
                s.waiting_vblank = false;
                s.presentation_feedback = None;
            }
            // Re-scan connectors after resume in case monitors were plugged/unplugged during suspend or VT switch!
            hotplug_pending.set(true);
            state.dpms_dirty = true;
            state.night_light_dirty = true;
            state.vrr_dirty = true;
            state.mark_dirty();
        }

        // Never issue DRM modeset / page-flip calls while another VT owns the GPU
        if !session_active.get() || !session.is_active() {
            state.space.refresh();
            state.popups.cleanup();
            let _ = state.display_handle.flush_clients();
            if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(100)), state) {
                error!(error = %err, "calloop dispatch error");
                break;
            }
            let _ = state.display_handle.flush_clients();
            continue;
        }

        // Apply Night-Light DRM CRTC Gamma-LUT when toggled or temperature changed
        if state.night_light_dirty {
            state.night_light_dirty = false;
            for s in &mut surfaces {
                let hw = apply_crtc_gamma(
                    &drm,
                    s.crtc,
                    state.night_light_enabled,
                    state.night_light_temp_k,
                );
                if hw != s.gamma_hw {
                    info!(
                        output = %s.output.name(),
                        method = if hw { "gamma LUT" } else { "renderer tint" },
                        "night light method"
                    );
                }
                s.gamma_hw = hw;
            }
            state.night_light_method = if surfaces.iter().all(|s| s.gamma_hw) {
                NightLightMethod::Hardware
            } else {
                NightLightMethod::Shader
            };
            // The tint is a render element: repaint so toggling shows up right away.
            if surfaces.iter().any(|s| !s.gamma_hw) {
                state.mark_dirty();
            }
        }

        // Apply DPMS power state (global idle blanking or docked laptop clamshell internal panel off)
        if state.dpms_dirty {
            state.dpms_dirty = false;
            for s in &mut surfaces {
                // The panel behind a closed lid: clients must not see it as a monitor.
                let in_use = state.outputs.contains(&s.output);
                if !in_use {
                    if let Some(global) = s.global.take() {
                        state.retire_output_global(global);
                    }
                } else if s.global.is_none() {
                    s.global = Some(s.output.create_global::<VexelState>(&state.display_handle));
                }
                let want_off = state.dpms_off || !in_use;
                if want_off != s.dpms_powered_off {
                    apply_connector_dpms(&drm, s.connector, want_off);
                    s.dpms_powered_off = want_off;
                    if !want_off {
                        s.compositor.reset_buffer_ages();
                        s.force_full_frames = 3;
                    }
                }
            }
        }

        // Apply Variable Refresh Rate (VRR_ENABLED) per-output only on vrr_capable panels!
        let vrr_forced = state.vrr_dirty;
        state.vrr_dirty = false;
        let mut any_vrr = false;
        for s in &mut surfaces {
            let want_vrr = s.vrr_capable && state.desired_vrr_for_output(&s.output.name());
            any_vrr |= want_vrr;
            if s.vrr_capable && (vrr_forced || want_vrr != s.last_vrr_active) {
                s.last_vrr_active = want_vrr;
                apply_crtc_vrr(&drm, s.crtc, want_vrr);
            }
        }
        state.last_vrr_active = any_vrr;

        // Dynamic DRM connector hotplug (bare-metal monitor plug/unplug + virtual GPU live resize).
        // Driven by udev DRM hotplug events; falls back to a gentle 2s check only on virtual GPUs if udev is unavailable.
        let check_hotplug = hotplug_pending.replace(false);
        let virtual_poll = is_virtual_drm
            && !udev_hotplug_active
            && surfaces
                .iter()
                .any(|s| s.last_mode_poll.elapsed() >= Duration::from_secs(2));
        if check_hotplug || virtual_poll {
            let mut layout_changed = false;
            let now = Instant::now();
            for s in &mut surfaces {
                s.last_mode_poll = now;
            }

            if let Ok(res_handles) = drm.resource_handles() {
                // 1. Remove disconnected outputs (keep at least 0 safely; relayout afterward)
                let mut idx = 0;
                while idx < surfaces.len() {
                    let conn = surfaces[idx].connector;
                    let still_connected = drm
                        .get_connector(conn, true)
                        .map(|c| c.state() == connector::State::Connected)
                        .unwrap_or(false);
                    if !still_connected {
                        let removed = surfaces.remove(idx);
                        let removed_name = removed.output.name();
                        info!(output = %removed_name, "DRM monitor disconnected — removing output");
                        used_crtcs.remove(&removed.crtc);
                        // Fails its screencopies, closes its layer surfaces (the panel
                        // re-creates them on an output that is left) and takes it out
                        // of the layout.
                        state.remove_output(&removed.output);
                        if let Some(global) = removed.global {
                            state.retire_output_global(global);
                        }
                        layout_changed = true;
                    } else {
                        idx += 1;
                    }
                }

                // 2. Check existing connected outputs for preferred mode changes (e.g. QEMU resize / EDID switch)
                for s in &mut surfaces {
                    let Ok(conn_info) = drm.get_connector(s.connector, true) else {
                        continue;
                    };
                    // A configured mode (vexel.kdl / monitor profile) beats the preferred one.
                    let Some(pref_mode) =
                        configured_drm_mode(state, &s.output.name(), conn_info.modes())
                            .or_else(|| pick_best_drm_mode(conn_info.modes(), preferred_env_mode))
                    else {
                        continue;
                    };
                    if pref_mode.size() != s.current_drm_mode.size() {
                        let (nw, nh) = pref_mode.size();
                        if nw >= 640 && nh >= 480 {
                            match s.compositor.use_mode(pref_mode) {
                                Ok(()) => {
                                    let refresh = mode_refresh_mhz(&pref_mode);
                                    let (phys_w, phys_h) = conn_info.size().unwrap_or((0, 0));
                                    let out_mode = OutputMode {
                                        size: (nw as i32, nh as i32).into(),
                                        refresh,
                                    };
                                    let (new_scale, new_dpi) = recommend_output_scale(
                                        &s.output.name(),
                                        nw,
                                        nh,
                                        phys_w,
                                        phys_h,
                                        is_virtual_drm,
                                        virtual_host_dpi,
                                        &state.config.output_scales,
                                        state.output_scale_f64(),
                                        cli_scale_override,
                                    );
                                    let prev_scale = s.output.current_scale().fractional_scale();
                                    let scale_changed = (new_scale - prev_scale).abs() > 1e-4;
                                    s.current_drm_mode = pref_mode;
                                    s.phys_size = (nw as i32, nh as i32).into();
                                    s.output.change_current_state(
                                        Some(out_mode),
                                        None,
                                        scale_changed.then_some(
                                            smithay::output::Scale::Fractional(new_scale),
                                        ),
                                        None,
                                    );
                                    s.output.set_preferred(out_mode);
                                    if scale_changed {
                                        if state.primary_output().as_ref() == Some(&s.output) {
                                            state.theme.typography.ui_scale = new_scale as f32;
                                        }
                                        let mut map = layer_map_for_output(&s.output);
                                        map.arrange();
                                        for layer in map.layers() {
                                            VexelState::set_surface_tree_preferred_scale(
                                                layer.wl_surface(),
                                                new_scale,
                                            );
                                            layer.layer_surface().send_pending_configure();
                                        }
                                        let out_name = s.output.name();
                                        for window in state.space.elements() {
                                            if state
                                                .output_for_window(window)
                                                .as_ref()
                                                .map(|o| o.name())
                                                == Some(out_name.clone())
                                            {
                                                VexelState::set_window_preferred_scale(
                                                    window, new_scale,
                                                );
                                            }
                                        }
                                        state.title_cache.clear();
                                        state.wallpaper_cache.clear();
                                        state.blurred_wallpaper_cache.clear();
                                        state.alt_tab_cache = None;
                                        state.notify_shell("theme_changed");
                                    }
                                    s.compositor.reset_buffer_ages();
                                    s.force_full_frames = 4;
                                    s.waiting_vblank = false;
                                    layout_changed = true;
                                    info!(
                                        output = %s.output.name(),
                                        width = nw,
                                        height = nh,
                                        dpi = ?new_dpi.map(|d| d.round() as u32),
                                        scale = new_scale,
                                        "live-resized DRM output mode"
                                    );
                                }
                                Err(err) => {
                                    warn!(
                                        output = %s.output.name(),
                                        error = %err,
                                        "failed to live-resize DRM output mode"
                                    );
                                }
                            }
                        }
                    }
                }

                // 3. Add newly connected monitors (HDMI / USB-C dock / DisplayPort hotplug)
                let fallback_scale = state.output_scale_f64();
                for &conn_handle in res_handles.connectors() {
                    if surfaces.iter().any(|s| s.connector == conn_handle) {
                        continue;
                    }
                    let Ok(conn_info) = drm.get_connector(conn_handle, true) else {
                        continue;
                    };
                    if conn_info.state() != connector::State::Connected {
                        continue;
                    }
                    let Some(drm_mode) = pick_best_drm_mode(conn_info.modes(), preferred_env_mode)
                    else {
                        continue;
                    };

                    let mut chosen_crtc = None;
                    for &enc_handle in conn_info.encoders() {
                        if let Ok(enc_info) = drm.get_encoder(enc_handle) {
                            for crtc_handle in res_handles.filter_crtcs(enc_info.possible_crtcs()) {
                                if !used_crtcs.contains(&crtc_handle) {
                                    chosen_crtc = Some(crtc_handle);
                                    break;
                                }
                            }
                        }
                        if chosen_crtc.is_some() {
                            break;
                        }
                    }
                    let Some(crtc_handle) = chosen_crtc else {
                        warn!(connector = ?conn_handle, "hotplug: no free CRTC for new monitor");
                        continue;
                    };

                    let drm_surface = match drm.create_surface(
                        crtc_handle,
                        drm_mode,
                        &[conn_handle],
                    ) {
                        Ok(s) => s,
                        Err(err) => {
                            warn!(connector = ?conn_handle, error = %err, "hotplug: failed to create DrmSurface");
                            continue;
                        }
                    };

                    let conn_name =
                        format!("{:?}-{}", conn_info.interface(), conn_info.interface_id());
                    let (phys_w, phys_h) = conn_info.size().unwrap_or((0, 0));
                    let (w, h) = drm_mode.size();
                    let refresh = mode_refresh_mhz(&drm_mode);

                    let output = Output::new(
                        conn_name.clone(),
                        PhysicalProperties {
                            size: (phys_w as i32, phys_h as i32).into(),
                            subpixel: Subpixel::Unknown,
                            make: "VEXEL".into(),
                            model: conn_name.clone(),
                        },
                    );
                    let global = output.create_global::<VexelState>(&state.display_handle);
                    let out_mode = OutputMode {
                        size: (w as i32, h as i32).into(),
                        refresh: refresh.max(24_000),
                    };
                    let (out_scale, out_dpi) = recommend_output_scale(
                        &conn_name,
                        w,
                        h,
                        phys_w,
                        phys_h,
                        is_virtual_drm,
                        virtual_host_dpi,
                        &state.config.output_scales,
                        fallback_scale,
                        cli_scale_override,
                    );
                    output.change_current_state(
                        Some(out_mode),
                        Some(Transform::Normal),
                        Some(smithay::output::Scale::Fractional(out_scale)),
                        Some((0, 0).into()),
                    );
                    output.set_preferred(out_mode);

                    let allocator = GbmAllocator::new(
                        gbm.clone(),
                        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
                    );
                    let exporter = GbmFramebufferExporter::new(gbm.clone(), None);
                    let cursor_gbm = if no_hw_cursors {
                        None
                    } else {
                        Some(gbm.clone())
                    };
                    let compositor = match DrmCompositor::new(
                        &output,
                        drm_surface,
                        None,
                        allocator,
                        exporter,
                        color_formats,
                        render_formats.clone(),
                        drm.cursor_size(),
                        cursor_gbm,
                    ) {
                        Ok(c) => c,
                        Err(err) => {
                            error!(output = %conn_name, error = %err, "hotplug: failed to create DrmCompositor");
                            state.retire_output_global(global);
                            continue;
                        }
                    };

                    used_crtcs.insert(crtc_handle);
                    info!(
                        output = %conn_name,
                        width = w,
                        height = h,
                        dpi = ?out_dpi.map(|d| d.round() as u32),
                        scale = out_scale,
                        refresh_hz = drm_mode.vrefresh(),
                        "hotplug: added new DRM/KMS monitor"
                    );
                    let vrr_capable = connector_is_vrr_capable(&drm, conn_handle);
                    state.outputs.push(output.clone());
                    surfaces.push(DrmOutputSurface {
                        connector: conn_handle,
                        crtc: crtc_handle,
                        current_drm_mode: drm_mode,
                        output,
                        global: Some(global),
                        compositor,
                        phys_size: (w as i32, h as i32).into(),
                        last_scale: out_scale,
                        force_full_frames: 0,
                        last_damage_gen: 0,
                        last_rendered_gen: 0,
                        last_full_redraw: Instant::now(),
                        last_frame_sent_gen: 0,
                        last_frame_sent: Instant::now(),
                        last_mode_poll: Instant::now(),
                        last_vrr_active: false,
                        vrr_capable,
                        dpms_powered_off: false,
                        waiting_vblank: false,
                        last_queue: Instant::now(),
                        presentation_feedback: None,
                        gamma_hw: true,
                        night_tint: NightLightTint::default(),
                    });
                    state.dpms_dirty = true;
                    state.night_light_dirty = true;
                    state.vrr_dirty = true;
                    layout_changed = true;
                }
            }

            if layout_changed {
                // With the lid closed the built-in panel is only used if it is the last one.
                state.sync_lid_outputs();
                state.outputs_changed();
            }
        }

        // Apply configured output modes (vexel.kdl, monitor profiles, Settings) with a real
        // modeset. Scale and position are handled by the regular relayout.
        if std::mem::take(&mut state.output_modes_dirty) {
            let mut mode_changed = false;
            for s in &mut surfaces {
                let name = s.output.name();
                let Ok(conn_info) = drm.get_connector(s.connector, false) else {
                    continue;
                };
                let Some(target) = configured_drm_mode(state, &name, conn_info.modes()) else {
                    continue;
                };
                if target.size() == s.current_drm_mode.size()
                    && mode_refresh_mhz(&target) == mode_refresh_mhz(&s.current_drm_mode)
                {
                    continue;
                }
                match s.compositor.use_mode(target) {
                    Ok(()) => {
                        let (nw, nh) = target.size();
                        s.current_drm_mode = target;
                        s.phys_size = (nw as i32, nh as i32).into();
                        s.output.change_current_state(
                            Some(OutputMode {
                                size: (nw as i32, nh as i32).into(),
                                refresh: mode_refresh_mhz(&target),
                            }),
                            None,
                            None,
                            None,
                        );
                        s.compositor.reset_buffer_ages();
                        s.force_full_frames = 4;
                        s.waiting_vblank = false;
                        mode_changed = true;
                        info!(output = %name, width = nw, height = nh, refresh_mhz = mode_refresh_mhz(&target), "applied configured output mode");
                    }
                    Err(err) => {
                        warn!(output = %name, error = %err, "failed to apply configured output mode")
                    }
                }
            }
            if mode_changed {
                state.relayout_outputs();
                state.clamp_windows_to_outputs();
                state.pointer_location =
                    state.clamp_pointer_to_outputs(state.pointer_location, state.pointer_location);
                state.notify_shell("theme_changed");
                state.mark_dirty();
            }
        }

        // Capture live window thumbnails once when Alt+Tab switcher is active
        if state.alt_tab.is_some() {
            capture_missing_alt_tab_thumbs(&mut renderer, state);
        }
        // Taskbar hover previews request single thumbnails outside Alt+Tab.
        fulfill_pending_window_thumb(&mut renderer, state);
        state.expire_screenshots();

        // Render each output that is ready for a new frame
        let clear_color = state.bg_clear_color();
        let elapsed = state.start_time.elapsed();
        let animating = state.prune_finished_animations();
        fulfill_image_captures(&mut renderer, state, &mut cursor_atlas, animating);

        for s in &mut surfaces {
            if s.dpms_powered_off || !state.outputs.contains(&s.output) {
                continue;
            }
            if s.waiting_vblank && s.last_queue.elapsed() < Duration::from_millis(250) {
                continue;
            }
            if s.waiting_vblank {
                // Safety fallback for virtual GPUs that occasionally drop a VBlank IRQ
                let _ = s.compositor.frame_submitted();
                s.waiting_vblank = false;
                s.presentation_feedback = None;
                send_output_frames(state, &s.output, elapsed);
                s.last_frame_sent_gen = state.output_damage_generation(&s.output.name());
                s.last_frame_sent = Instant::now();
            }

            let refresh_hz = s
                .output
                .current_mode()
                .map(|m| (m.refresh.max(24_000) / 1000) as u64)
                .unwrap_or(60);
            let frame_fallback_ms = (1000 / refresh_hz.max(24)).clamp(4, 16);

            let cur_scale_f64 = s.output.current_scale().fractional_scale();
            if (cur_scale_f64 - s.last_scale).abs() > 1e-4 {
                s.last_scale = cur_scale_f64;
                // Smithay's OutputDamageTracker only invalidates on size/transform/clear_color
                // changes, NOT scale-only changes! Reset buffer ages and recreate the internal
                // damage tracker, then force full-frame repaints across all swapchain slots so
                // virtio-gpu/KMS never alternates between stale and newly-scaled buffers.
                s.compositor.reset_buffer_ages();
                s.compositor
                    .set_output_mode_source(OutputModeSource::Static {
                        size: s.phys_size,
                        scale: Scale::from(cur_scale_f64),
                        transform: s.output.current_transform(),
                    });
                s.compositor.set_output_mode_source((&s.output).into());
                s.force_full_frames = 4;
            }

            let out_name = s.output.name();
            let shot_path = state.take_screenshot_for(&s.output);
            let out_gen = state.output_damage_generation(&out_name);
            let has_screencopy = state.pending_screencopies.iter().any(|r| {
                !r.send_damage && (r.output_name == out_name || r.output_name == "unknown")
            });
            // Periodic full repaints on virtual/software DRM are only needed while something
            // changed since the last full redraw; a static screen stays at 0 FPS.
            let need_full_refresh = s.force_full_frames > 0
                || (force_full_redraw
                    && state.damage_generation != s.last_damage_gen
                    && s.last_full_redraw.elapsed() >= Duration::from_millis(500));
            if out_gen == s.last_rendered_gen
                && !animating
                && shot_path.is_none()
                && !has_screencopy
                && !need_full_refresh
            {
                if out_gen != s.last_frame_sent_gen
                    && s.last_frame_sent.elapsed() >= Duration::from_millis(frame_fallback_ms)
                {
                    send_output_frames(state, &s.output, elapsed);
                    s.last_frame_sent_gen = out_gen;
                    s.last_frame_sent = Instant::now();
                }
                continue;
            }
            let render_gen = out_gen;

            let out_geo = state.output_geometry_or_default(Some(&s.output));
            let scale = Scale::from(cur_scale_f64);
            let mut elements = collect_output_elements(&mut renderer, state, &s.output);

            if let Some(shot_path) = shot_path {
                // Upright, as the user sees it (the mode size is that of an unrotated monitor).
                crate::winit::capture_offscreen_elements(
                    &mut renderer,
                    s.output.current_transform().transform_size(s.phys_size),
                    scale,
                    &elements,
                    clear_color,
                    &shot_path,
                );
            }

            // Fulfill zwlr-screencopy-v1 requests (split by overlay_cursor flag!)
            let (sc_with_cursor, sc_no_cursor): (Vec<_>, Vec<_>) = state
                .take_screencopies_for(&s.output.name())
                .into_iter()
                .partition(|r| r.overlay_cursor);
            if !sc_no_cursor.is_empty() {
                fulfill_screencopies_offscreen(
                    &mut renderer,
                    s.phys_size,
                    scale,
                    buffer_transform(&s.output),
                    &elements,
                    clear_color,
                    sc_no_cursor,
                );
            }

            // Dynamic cursor (WM override, client wl_surface, or wp-cursor-shape-v1!) when pointer is on this output
            if out_geo.to_f64().contains(state.pointer_location) {
                let local_ptr = state.pointer_location - out_geo.loc.to_f64();
                let mut cursor_elems = Vec::with_capacity(2);
                cursor_atlas.push_active_cursor(
                    &mut cursor_elems,
                    &mut renderer,
                    &state.cursor_status,
                    state.wm_cursor_override,
                    local_ptr,
                    scale,
                    !no_hw_cursors,
                );
                for (idx, ce) in cursor_elems.into_iter().enumerate() {
                    elements.insert(idx, ce);
                }
            }

            if !sc_with_cursor.is_empty() {
                fulfill_screencopies_offscreen(
                    &mut renderer,
                    s.phys_size,
                    scale,
                    buffer_transform(&s.output),
                    &elements,
                    clear_color,
                    sc_with_cursor,
                );
            }

            // Night Light without a gamma LUT: tint the frame in the renderer. It goes on top
            // of everything (cursor included, like the LUT) but after the screenshot and
            // screencopy captures, which must stay untinted. Planes would bypass the tint, so
            // this frame is composited entirely on the primary plane.
            let mut frame_flags = frame_flags;
            if state.night_light_enabled && !s.gamma_hw {
                let size = s.output.current_transform().transform_size(s.phys_size);
                let gains = kelvin_to_rgb_gains(state.night_light_temp_k);
                if let Some(tint) = s.night_tint.element(size, gains) {
                    elements.insert(0, VexelRenderElement::Tint(tint));
                    frame_flags = FrameFlags::empty();
                }
            }

            // On virtual/software DRM drivers (bochs-drm, virtio-gpu 2D, llvmpipe/kms_swrast),
            // partial damage / FB_DAMAGE_CLIPS can leave stale pixels burned into the framebuffer.
            // Resetting buffer ages when state changed forces a genuine full-frame repaint even
            // when an opaque wallpaper covers the entire output.
            if force_full_redraw || s.force_full_frames > 0 {
                let dirty = s.force_full_frames > 0
                    || state.damage_generation != s.last_damage_gen
                    || s.last_full_redraw.elapsed() >= Duration::from_millis(500);
                if dirty {
                    s.compositor.reset_buffer_ages();
                    s.last_damage_gen = state.damage_generation;
                    s.last_full_redraw = Instant::now();
                }
            }

            match s
                .compositor
                .render_frame(&mut renderer, &elements, clear_color, frame_flags)
            {
                Ok(res) => {
                    s.last_rendered_gen = render_gen;
                    if s.force_full_frames > 0 {
                        s.force_full_frames -= 1;
                    }
                    if !res.is_empty {
                        if res.needs_sync() {
                            if let PrimaryPlaneElement::Swapchain(ref elem) = res.primary_element {
                                if let Err(err) = elem.sync.wait() {
                                    warn!(
                                        output = %s.output.name(),
                                        error = ?err,
                                        "DRM swapchain sync wait failed"
                                    );
                                }
                            }
                        }
                        if let Err(err) = s.compositor.queue_frame(()) {
                            warn!(output = %s.output.name(), error = %err, "queue_frame failed — resetting KMS surface state");
                            let _ = s.compositor.reset_state();
                            s.compositor.reset_buffer_ages();
                            s.force_full_frames = 2;
                            send_output_frames(state, &s.output, elapsed);
                            s.last_frame_sent_gen = render_gen;
                            s.last_frame_sent = Instant::now();
                        } else {
                            s.waiting_vblank = true;
                            s.last_queue = Instant::now();
                            s.presentation_feedback =
                                Some(take_output_presentation_feedback(state, &s.output));
                        }
                    } else if render_gen != s.last_frame_sent_gen
                        && s.last_frame_sent.elapsed() >= Duration::from_millis(frame_fallback_ms)
                    {
                        // Client committed a bare frame callback without buffer damage
                        send_output_frames(state, &s.output, elapsed);
                        s.last_frame_sent_gen = render_gen;
                        s.last_frame_sent = Instant::now();
                    }
                }
                Err(err) => {
                    error!(output = %s.output.name(), error = %err, "DRM render_frame failed");
                    // Advance last_rendered_gen to prevent a 250Hz error spin-loop
                    s.last_rendered_gen = render_gen;
                    let _ = s.compositor.reset_state();
                    s.compositor.reset_buffer_ages();
                }
            }
        }

        state.reap_children();
        state.check_session_daemons();
        state.check_idle_lock();
        state.check_idle_suspend();
        state.space.refresh();
        state.popups.cleanup();

        let _ = state.display_handle.flush_clients();
        // All inputs, DRM VBlanks, Wayland clients, IPC & udev wake calloop immediately (0ms).
        // `drm_notifier` is an epoll FD, so waiting_vblank does not need 8ms busy-polling!
        let any_waiting_vblank = surfaces
            .iter()
            .any(|s| s.waiting_vblank && !s.dpms_powered_off);
        let any_pending_frame = surfaces.iter().any(|s| {
            if s.dpms_powered_off {
                return false;
            }
            let name = s.output.name();
            state.output_damage_generation(&name) != s.last_frame_sent_gen
                || s.force_full_frames > 0
                || state.screenshot_index_for(&s.output).is_some()
        });
        let sleep_ms = if animating {
            // Pace animations to the fastest active display refresh rate
            let max_hz = surfaces
                .iter()
                .filter(|s| !s.dpms_powered_off)
                .filter_map(|s| {
                    s.output
                        .current_mode()
                        .map(|m| (m.refresh.max(24_000) / 1000) as u64)
                })
                .max()
                .unwrap_or(60);
            (1000 / max_hz.max(24)).clamp(4, 16)
        } else if any_pending_frame || !state.pending_window_thumbs.is_empty() {
            8
        } else if any_waiting_vblank {
            // VBlank IRQ wakes calloop in 0ms; 100ms is only the safety watchdog for virtual GPUs
            100
        } else {
            // Deep tickless idle sleep (wakes in 0ms on any input/Wayland/DRM/IPC/udev event)
            1000
        };
        if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(sleep_ms)), state) {
            error!(error = %err, "calloop dispatch error");
            break;
        }
        let _ = state.display_handle.flush_clients();
        if state.should_exit {
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_monitors_auto_scale_from_96_dpi_baseline() {
        let empty = HashMap::new();
        // 24" 1080p (92 DPI) -> 1.0 (even when default fallback_scale is 1.25 from vexel.kdl)
        let (s, _) = recommend_output_scale(
            "DP-1", 1920, 1080, 527, 296, false, None, &empty, 1.25, false,
        );
        assert_eq!(s, 1.0);
        // 27" 1440p (109 DPI) -> 1.0
        let (s, _) = recommend_output_scale(
            "DP-1", 2560, 1440, 597, 336, false, None, &empty, 1.25, false,
        );
        assert_eq!(s, 1.0);
        // 32" 4K (138 DPI) -> 1.5
        let (s, _) = recommend_output_scale(
            "DP-1", 3840, 2160, 708, 398, false, None, &empty, 1.25, false,
        );
        assert_eq!(s, 1.5);
        // 28" 3840x2560 (164 DPI) -> 1.75
        let (s, _) = recommend_output_scale(
            "DP-1", 3840, 2560, 594, 396, false, None, &empty, 1.25, false,
        );
        assert_eq!(s, 1.75);
        // 24" 4K (185 DPI) -> 2.0
        let (s, _) = recommend_output_scale(
            "DP-1", 3840, 2160, 527, 296, false, None, &empty, 1.25, false,
        );
        assert_eq!(s, 2.0);
        // 14" 1080p laptop (158 DPI) capped by 720p logical floor -> 1.5
        let (s, _) = recommend_output_scale(
            "eDP-1", 1920, 1080, 309, 174, false, None, &empty, 1.25, false,
        );
        assert_eq!(s, 1.5);
    }

    #[test]
    fn virtual_drm_ignores_synthetic_100dpi_edid_and_uses_host_hint_or_resolution() {
        let empty = HashMap::new();
        // QEMU synthetic 100-DPI EDID on 2560x1440 with host DPI 163 -> 1.75 (not blocked by 1.25 fallback!)
        let (s, dpi) = recommend_output_scale(
            "Virtual-1",
            2560,
            1440,
            650,
            366,
            true,
            Some(163.0),
            &empty,
            1.25,
            false,
        );
        assert_eq!(s, 1.75);
        assert_eq!(dpi, Some(163.0));

        // QEMU synthetic 100-DPI EDID on 1920x1080 with host DPI 192 -> 1.5 (logical 1280x720)
        let (s, _) = recommend_output_scale(
            "Virtual-1",
            1920,
            1080,
            488,
            274,
            true,
            Some(192.0),
            &empty,
            1.25,
            false,
        );
        assert_eq!(s, 1.5);

        // Generic VM without host DPI hint maximized to 4K -> 1.75 resolution fallback
        let (s, dpi) = recommend_output_scale(
            "Virtual-1",
            3840,
            2160,
            975,
            549,
            true,
            None,
            &empty,
            1.25,
            false,
        );
        assert_eq!(s, 1.75);
        assert_eq!(dpi, None);
    }

    #[test]
    fn explicit_overrides_always_win_and_dmi_sku_parses() {
        let mut per_out = HashMap::new();
        per_out.insert("Virtual-1".to_string(), 1.25);

        let (s, _) = recommend_output_scale(
            "Virtual-1",
            3840,
            2160,
            975,
            549,
            true,
            Some(192.0),
            &per_out,
            1.0,
            false,
        );
        assert_eq!(s, 1.25);

        let (s, _) = recommend_output_scale(
            "Virtual-1",
            3840,
            2160,
            975,
            549,
            true,
            Some(192.0),
            &per_out,
            2.0,
            true,
        );
        assert_eq!(s, 2.0);

        assert_eq!(parse_dpi_from_dmi_sku("vexel-dpi:168"), Some(168.0));
        assert_eq!(
            parse_dpi_from_dmi_sku("foo vexel-dpi:192.5 bar"),
            Some(192.5)
        );
        assert_eq!(parse_dpi_from_dmi_sku("not-a-dpi"), None);
    }
}
