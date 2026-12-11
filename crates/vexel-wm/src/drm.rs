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
        renderer::{
            element::{solid::SolidColorRenderElement, Id, Kind},
            gles::GlesRenderer,
            utils::CommitCounter,
            ImportDma,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{self, UdevBackend, UdevEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        drm::{
            control::{connector, crtc, Device as ControlDevice, Mode as DrmMode, ModeTypeFlags},
            Device as BasicDrmDevice,
        },
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::backend::GlobalId,
    },
    utils::{DeviceFd, Physical, Rectangle, Scale, Size, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::{error, info, warn};

use crate::cursors::CursorAtlas;
use crate::decorations::{capture_missing_alt_tab_thumbs, VexelRenderElement};
use crate::input::process_input_event;
use crate::screencopy::fulfill_screencopies_offscreen;
use crate::state::{build_gamma_lut, VexelState};
use crate::winit::collect_output_elements;

type VexelDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

struct DrmOutputSurface {
    connector: connector::Handle,
    crtc: crtc::Handle,
    current_drm_mode: DrmMode,
    output: Output,
    _global: GlobalId,
    compositor: VexelDrmCompositor,
    phys_size: Size<i32, Physical>,
    bg_elem_id: Id,
    bg_commit: CommitCounter,
    last_damage_gen: u64,
    last_full_redraw: Instant,
    last_frame_sent_gen: u64,
    last_frame_sent: Instant,
    last_mode_poll: Instant,
    waiting_vblank: bool,
    last_queue: Instant,
}

fn apply_crtc_gamma(drm: &DrmDevice, crtc: crtc::Handle, enabled: bool, temp_k: u32) {
    let Ok(info) = drm.get_crtc(crtc) else {
        return;
    };
    let len = info.gamma_length() as usize;
    if len < 2 {
        return;
    }
    let (r, g, b) = build_gamma_lut(len, enabled, temp_k);
    if let Err(err) = drm.set_gamma(crtc, &r, &g, &b) {
        warn!(crtc = ?crtc, error = %err, "failed to apply DRM CRTC gamma LUT");
    }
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

fn send_output_frames(state: &VexelState, output: &Output, elapsed: Duration) {
    state.space.elements().for_each(|window| {
        window.send_frame(
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    });
    let map = layer_map_for_output(output);
    for layer in map.layers() {
        layer.send_frame(
            output,
            elapsed,
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }
}

fn parse_preferred_mode_env() -> Option<(u16, u16)> {
    let raw = std::env::var("VEXEL_DRM_MODE").ok()?;
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

fn is_virtual_drm_driver(driver: &str) -> bool {
    matches!(
        driver.to_ascii_lowercase().as_str(),
        "bochs-drm" | "bochs" | "virtio_gpu" | "qxl" | "vmwgfx" | "simpledrm" | "vkms" | "cirrus"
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

fn find_drm_gpu(seat_name: &str) -> Result<PathBuf, String> {
    if let Ok(Some(primary)) = udev::primary_gpu(seat_name) {
        return Ok(primary);
    }
    if let Ok(gpus) = udev::all_gpus(seat_name) {
        if let Some(first) = gpus.into_iter().next() {
            return Ok(first);
        }
    }
    let fallback = PathBuf::from("/dev/dri/card0");
    if fallback.exists() {
        return Ok(fallback);
    }
    Err("no DRM GPU device found under /dev/dri".to_string())
}

fn recommend_output_scale(
    conn_name: &str,
    width_px: u16,
    phys_w_mm: u32,
    output_scales: &HashMap<String, f32>,
    fallback_scale: f64,
    cli_override: bool,
) -> (f64, Option<f64>) {
    let dpi = if phys_w_mm > 0 {
        Some((width_px as f64) / (phys_w_mm as f64 / 25.4))
    } else {
        None
    };

    if cli_override {
        return (fallback_scale.clamp(0.5, 3.0), dpi);
    }

    if let Some(&configured) = output_scales.get(conn_name) {
        return ((configured as f64).clamp(0.5, 3.0), dpi);
    }

    // Auto-DPI scaling for real physical monitors with EDID dimensions:
    // e.g. 28" 3840x2560 (164 DPI) -> 1.5x, 27" 2560x1440 (109 DPI) -> 1.0x, 14" 2880x1800 -> 2.25x
    if let Some(d) = dpi {
        if (70.0..=400.0).contains(&d) {
            let snapped = ((d / 108.0) * 4.0).round() / 4.0;
            return (snapped.clamp(1.0, 2.5), Some(d));
        }
    }

    (fallback_scale.clamp(0.5, 3.0), dpi)
}

pub fn run_drm_backend(
    event_loop: &mut EventLoop<'static, VexelState>,
    state: &mut VexelState,
    cli_scale_override: bool,
) -> Result<(), String> {
    let (mut session, session_notifier) = LibSeatSession::new()
        .map_err(|e| format!("failed to open libseat session (are you on a TTY with logind/seatd?): {e}"))?;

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

    let gbm = GbmDevice::new(drm_fd.clone())
        .map_err(|e| format!("failed to create GbmDevice: {e}"))?;

    let egl_display = unsafe { EGLDisplay::new(gbm.clone()) }
        .map_err(|e| format!("failed to initialize EGLDisplay on GBM: {e}"))?;
    let egl_context = EGLContext::new(&egl_display)
        .map_err(|e| format!("failed to create EGLContext: {e}"))?;
    let mut renderer = unsafe { GlesRenderer::new(egl_context) }
        .map_err(|e| format!("failed to create GlesRenderer: {e}"))?;

    // Advertise zwp-linux-dmabuf-v1 for zero-copy hardware-accelerated GPU clients (Firefox, mpv, games, VirGL)
    {
        let dmabuf_formats = renderer.dmabuf_formats();
        let format_count = dmabuf_formats.iter().count();
        let feedback = DrmNode::from_path(&gpu_path)
            .ok()
            .and_then(|node| DmabufFeedbackBuilder::new(node.dev_id(), dmabuf_formats.clone()).build().ok());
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
        info!(formats = format_count, "advertised zwp-linux-dmabuf-v1 global (DRM/GBM)");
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

    let session_resumed = Rc::new(Cell::new(false));
    let session_resumed_cb = session_resumed.clone();
    let mut libinput_for_session = libinput_ctx.clone();
    loop_handle
        .insert_source(session_notifier, move |event, _, state| match event {
            SessionEvent::PauseSession => {
                info!("session paused (VT switch)");
                libinput_for_session.suspend();
            }
            SessionEvent::ActivateSession => {
                info!("session resumed (VT switch)");
                if let Err(err) = libinput_for_session.resume() {
                    warn!(error = ?err, "failed to resume libinput");
                }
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
                if matches!(event, UdevEvent::Changed { .. }) {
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
        let Some(&drm_mode) = preferred_env_mode
            .and_then(|(ew, eh)| conn_info.modes().iter().find(|m| m.size() == (ew, eh)))
            .or_else(|| {
                conn_info
                    .modes()
                    .iter()
                    .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            })
            .or_else(|| conn_info.modes().first())
        else {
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

        used_crtcs.insert(crtc_handle);
        let conn_name = format!("{:?}-{}", conn_info.interface(), conn_info.interface_id());
        let (phys_w, phys_h) = conn_info.size().unwrap_or((0, 0));
        let (w, h) = drm_mode.size();
        let refresh = (drm_mode.vrefresh() as i32) * 1000;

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
            refresh: refresh.max(60_000),
        };
        let (out_scale, out_dpi) = recommend_output_scale(
            &conn_name,
            w,
            phys_w,
            &state.config.output_scales,
            initial_scale,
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

        let cursor_gbm = if no_hw_cursors { None } else { Some(gbm.clone()) };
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
                continue;
            }
        };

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

        state.outputs.push(output.clone());
        surfaces.push(DrmOutputSurface {
            connector: conn_handle,
            crtc: crtc_handle,
            current_drm_mode: drm_mode,
            output,
            _global: global,
            compositor,
            phys_size: (w as i32, h as i32).into(),
            bg_elem_id: Id::new(),
            bg_commit: CommitCounter::default(),
            last_damage_gen: 0,
            last_full_redraw: Instant::now(),
            last_frame_sent_gen: 0,
            last_frame_sent: Instant::now(),
            last_mode_poll: Instant::now(),
            waiting_vblank: false,
            last_queue: Instant::now(),
        });
    }

    if surfaces.is_empty() {
        return Err("no usable connected DRM displays found".to_string());
    }

    state.relayout_outputs();
    let primary_geo = state.output_geometry_or_default(state.primary_output().as_ref());
    state.pointer_location = (
        primary_geo.size.w as f64 * 0.5,
        primary_geo.size.h as f64 * 0.5,
    )
        .into();

    // Track VBlank completions per CRTC via shared map updated by drm_notifier
    let vblank_done: Rc<RefCell<HashMap<crtc::Handle, bool>>> = Rc::new(RefCell::new(HashMap::new()));
    let vblank_cb = vblank_done.clone();
    loop_handle
        .insert_source(drm_notifier, move |event, _, _state| match event {
            DrmEvent::VBlank(crtc) => {
                vblank_cb.borrow_mut().insert(crtc, true);
            }
            DrmEvent::Error(err) => {
                error!(error = %err, "DRM event error");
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

    loop {
        // Drain Wayland, libinput, DRM VBlank & IPC events BEFORE rendering (0ms extra latency!)
        for _ in 0..8 {
            let _ = state.display_handle.flush_clients();
            if let Err(err) = event_loop.dispatch(Some(Duration::ZERO), state) {
                error!(error = %err, "calloop dispatch error");
                return Ok(());
            }
            let _ = state.display_handle.flush_clients();
        }

        // Process VBlank completions right after draining DRM events and pace client frame callbacks to VBlank!
        let elapsed_now = state.start_time.elapsed();
        {
            let mut done = vblank_done.borrow_mut();
            for s in &mut surfaces {
                if done.remove(&s.crtc).unwrap_or(false) {
                    if let Err(err) = s.compositor.frame_submitted() {
                        warn!(output = %s.output.name(), error = %err, "frame_submitted failed");
                    }
                    s.waiting_vblank = false;
                    send_output_frames(state, &s.output, elapsed_now);
                    s.last_frame_sent_gen = state.damage_generation;
                    s.last_frame_sent = Instant::now();
                }
            }
        }

        // Recover KMS state after VT switch back
        if session_resumed.replace(false) {
            for s in &mut surfaces {
                if let Err(err) = s.compositor.reset_state() {
                    warn!(output = %s.output.name(), error = %err, "DRM reset_state failed on resume");
                }
                s.waiting_vblank = false;
            }
            state.night_light_dirty = true;
            state.vrr_dirty = true;
        }

        // Apply Night-Light DRM CRTC Gamma-LUT when toggled or temperature changed
        if state.night_light_dirty {
            state.night_light_dirty = false;
            for s in &surfaces {
                apply_crtc_gamma(&drm, s.crtc, state.night_light_enabled, state.night_light_temp_k);
            }
        }

        // Apply Variable Refresh Rate (VRR_ENABLED) when mode or OnDemand condition changed
        let want_vrr = state.desired_vrr_enabled();
        if state.vrr_dirty || want_vrr != state.last_vrr_active {
            state.vrr_dirty = false;
            state.last_vrr_active = want_vrr;
            for s in &surfaces {
                apply_crtc_vrr(&drm, s.crtc, want_vrr);
            }
        }

        // Dynamic live mode resize for virtual GPUs (driven by udev DRM hotplug events;
        // falls back to a gentle 2s check only if UdevBackend is unavailable).
        let check_hotplug = hotplug_pending.replace(false);
        if is_virtual_drm && (check_hotplug || !udev_hotplug_active) {
            let mut layout_changed = false;
            for s in &mut surfaces {
                if !check_hotplug && s.last_mode_poll.elapsed() < Duration::from_secs(2) {
                    continue;
                }
                s.last_mode_poll = Instant::now();
                let Ok(conn_info) = drm.get_connector(s.connector, true) else {
                    continue;
                };
                let Some(&pref_mode) = conn_info
                    .modes()
                    .iter()
                    .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
                else {
                    continue;
                };
                if pref_mode.size() != s.current_drm_mode.size() {
                    let (nw, nh) = pref_mode.size();
                    if nw >= 640 && nh >= 480 {
                        match s.compositor.use_mode(pref_mode) {
                            Ok(()) => {
                                let refresh = (pref_mode.vrefresh() as i32) * 1000;
                                let out_mode = OutputMode {
                                    size: (nw as i32, nh as i32).into(),
                                    refresh: refresh.max(60_000),
                                };
                                s.current_drm_mode = pref_mode;
                                s.phys_size = (nw as i32, nh as i32).into();
                                s.output.change_current_state(Some(out_mode), None, None, None);
                                s.output.set_preferred(out_mode);
                                s.waiting_vblank = false;
                                layout_changed = true;
                                info!(
                                    output = %s.output.name(),
                                    width = nw,
                                    height = nh,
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
            if layout_changed {
                state.relayout_outputs();
                state.mark_dirty();
            }
        }

        // Capture live window thumbnails once when Alt+Tab switcher is active
        if state.alt_tab.is_some() {
            capture_missing_alt_tab_thumbs(&mut renderer, state);
        }

        // Render each output that is ready for a new frame
        let clear_color = state.bg_clear_color();
        let elapsed = state.start_time.elapsed();

        for s in &mut surfaces {
            if s.waiting_vblank && s.last_queue.elapsed() < Duration::from_millis(250) {
                continue;
            }
            if s.waiting_vblank {
                // Safety fallback for virtual GPUs that occasionally drop a VBlank IRQ
                let _ = s.compositor.frame_submitted();
                s.waiting_vblank = false;
                send_output_frames(state, &s.output, elapsed);
                s.last_frame_sent_gen = state.damage_generation;
                s.last_frame_sent = Instant::now();
            }

            let out_geo = state.output_geometry_or_default(Some(&s.output));
            let scale = Scale::from(s.output.current_scale().fractional_scale());
            let mut elements = collect_output_elements(&mut renderer, state, &s.output);

            if let Some(shot_path) = state.pending_screenshot.take() {
                crate::winit::capture_offscreen_elements(
                    &mut renderer,
                    s.phys_size,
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
                    &elements,
                    clear_color,
                    sc_with_cursor,
                );
            }

            // On virtual/software DRM drivers (bochs-drm, virtio-gpu 2D, llvmpipe/kms_swrast),
            // partial damage / FB_DAMAGE_CLIPS can leave stale pixels burned into the framebuffer.
            // Pushing a persistent full-output opaque background element whose CommitCounter only
            // bumps when input/Wayland state changed forces a clean full-frame repaint with zero
            // swapchain churn and zero idle CPU overhead.
            if force_full_redraw {
                let dirty = state.damage_generation != s.last_damage_gen
                    || s.last_full_redraw.elapsed() >= Duration::from_millis(500);
                if dirty {
                    s.bg_commit.increment();
                    s.last_damage_gen = state.damage_generation;
                    s.last_full_redraw = Instant::now();
                }
                let bg = SolidColorRenderElement::new(
                    s.bg_elem_id.clone(),
                    Rectangle::from_size(s.phys_size),
                    s.bg_commit,
                    clear_color,
                    Kind::Unspecified,
                );
                elements.push(VexelRenderElement::Solid(bg));
            }

            match s
                .compositor
                .render_frame(&mut renderer, &elements, clear_color, frame_flags)
            {
                Ok(res) => {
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
                            warn!(output = %s.output.name(), error = %err, "queue_frame failed");
                            send_output_frames(state, &s.output, elapsed);
                            s.last_frame_sent_gen = state.damage_generation;
                            s.last_frame_sent = Instant::now();
                        } else {
                            s.waiting_vblank = true;
                            s.last_queue = Instant::now();
                        }
                    } else if state.damage_generation != s.last_frame_sent_gen
                        && s.last_frame_sent.elapsed() >= Duration::from_millis(16)
                    {
                        // Client committed a bare frame callback without buffer damage
                        send_output_frames(state, &s.output, elapsed);
                        s.last_frame_sent_gen = state.damage_generation;
                        s.last_frame_sent = Instant::now();
                    }
                }
                Err(err) => {
                    error!(output = %s.output.name(), error = %err, "DRM render_frame failed");
                }
            }
        }

        state.check_idle_lock();
        let animating = state.prune_finished_animations();
        state.space.refresh();
        state.popups.cleanup();

        let _ = state.display_handle.flush_clients();
        // All inputs, DRM VBlanks, Wayland clients, IPC & udev wake calloop immediately (0ms).
        // Use a longer idle sleep when no VBlank or animation is in flight to eliminate idle CPU wakeups.
        let any_waiting_vblank = surfaces.iter().any(|s| s.waiting_vblank);
        let any_pending_frame = surfaces
            .iter()
            .any(|s| state.damage_generation != s.last_frame_sent_gen);
        let sleep_ms = if animating || any_waiting_vblank {
            8
        } else if any_pending_frame {
            12
        } else {
            50
        };
        if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(sleep_ms)), state) {
            error!(error = %err, "calloop dispatch error");
            break;
        }
        let _ = state.display_handle.flush_clients();
    }

    Ok(())
}
