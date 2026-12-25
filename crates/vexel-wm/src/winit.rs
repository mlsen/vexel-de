use std::path::Path;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{surface::render_elements_from_surface_tree, AsRenderElements, Kind},
            gles::{GlesRenderbuffer, GlesRenderer, GlesTarget},
            Bind, ExportMem, ImportDma, Offscreen,
        },
        winit::{self, WinitEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        winit::{dpi::LogicalSize, platform::pump_events::PumpStatus, window::WindowAttributes},
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::shell::wlr_layer::Layer,
};
use tracing::{error, info};

use crate::cursors::CursorAtlas;
use crate::decorations::{
    capture_missing_alt_tab_thumbs, fulfill_pending_window_thumb, push_alt_tab_overlay,
    push_monitor_seam, push_snap_divider, push_snap_preview, push_snap_preview_at, push_wallpaper,
    push_window_chrome, VexelRenderElement,
};
use crate::image_capture::fulfill_image_captures;
use crate::input::{process_input_event, release_all_pressed_keys};
use crate::screencopy::fulfill_screencopies_from_framebuffer;
use crate::state::VexelState;

pub fn push_layers_at(
    elements: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    output: &Output,
    layer_kind: Layer,
    output_offset: Point<i32, Logical>,
    scale: Scale<f64>,
) {
    let map = layer_map_for_output(output);
    for layer in map.layers_on(layer_kind).rev() {
        if let Some(geo) = map.layer_geometry(layer) {
            let loc = (geo.loc + output_offset).to_physical_precise_round(scale);
            let elems = layer.render_elements::<VexelRenderElement>(renderer, loc, scale, 1.0);
            elements.extend(elems);
        }
    }
}

/// Builds the complete front-to-back render element list for a single physical `Output` (used by DRM/KMS).
#[allow(dead_code)]
pub fn collect_output_elements(
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    output: &Output,
) -> Vec<VexelRenderElement> {
    let mut elements: Vec<VexelRenderElement> = Vec::new();
    let scale = Scale::from(output.current_scale().fractional_scale());
    let out_geo = state.output_geometry_or_default(Some(output));
    let out_origin = out_geo.loc;

    // Security boundary: when ext-session-lock-v1 is active, render ONLY the lock surface!
    if let Some(ref lock) = state.session_lock {
        if let Some(lock_surf) = lock.surfaces.get(&output.name()) {
            let elems: Vec<VexelRenderElement> = render_elements_from_surface_tree(
                renderer,
                lock_surf.wl_surface(),
                (0, 0),
                scale,
                1.0,
                Kind::Unspecified,
            );
            elements.extend(elems);
        }
        return elements;
    }

    let local_pointer = state.pointer_location - out_origin.to_f64();
    let focused_surface = state.seat.get_keyboard().and_then(|kb| kb.current_focus());

    // What is being dragged is right below the pointer, above everything else.
    push_dnd_icon(&mut elements, renderer, state, out_origin, scale);

    // 0. Alt+Tab / Super+Tab MRU Window Switcher (frontmost on active monitor!)
    if state.alt_tab.is_some()
        && state
            .active_output()
            .as_ref()
            .map(|ao| ao.name() == output.name())
            .unwrap_or(true)
    {
        push_alt_tab_overlay(&mut elements, renderer, state, output, out_origin, scale);
    }

    push_layers_at(
        &mut elements,
        renderer,
        output,
        Layer::Overlay,
        (0, 0).into(),
        scale,
    );

    if let Some((target_out, zone)) = state.snap_preview.clone() {
        if target_out == output.name() {
            push_snap_preview(&mut elements, state, output, zone, scale);
        }
    }

    let visible_windows: Vec<_> = state
        .space
        .elements()
        .rev()
        .filter(|w| state.window_is_visible(w))
        .filter_map(|w| state.space.element_location(w).map(|loc| (w.clone(), loc)))
        .collect();

    // Direct Scanout & Fullscreen Z-Order:
    // If the topmost visible window on this output is fullscreen, render it ABOVE Layer::Top
    // (taskbar) and omit occluded background/wallpaper elements so DRM/KMS can trigger Direct Scanout!
    let top_fullscreen = visible_windows.iter().find_map(|(w, loc)| {
        let wgeo = Rectangle::new(*loc, w.geometry().size);
        if out_geo.overlaps(wgeo) {
            if state.window_is_fullscreen(w) {
                Some((w.clone(), *loc))
            } else {
                None
            }
        } else {
            None
        }
    });
    let topmost_on_out_is_fullscreen = visible_windows
        .iter()
        .find(|(w, loc)| out_geo.overlaps(Rectangle::new(*loc, w.geometry().size)))
        .map(|(w, _)| state.window_is_fullscreen(w))
        .unwrap_or(false);

    if topmost_on_out_is_fullscreen {
        if let Some((fs_win, global_loc)) = top_fullscreen {
            let local_loc = global_loc - out_origin;
            let render_loc = (local_loc - fs_win.geometry().loc).to_physical_precise_round(scale);
            let win_elems =
                fs_win.render_elements::<VexelRenderElement>(renderer, render_loc, scale, 1.0);
            elements.extend(win_elems);
            return elements;
        }
    }

    let any_fullscreen_on_out = visible_windows.iter().any(|(w, loc)| {
        state.window_is_fullscreen(w) && out_geo.overlaps(Rectangle::new(*loc, w.geometry().size))
    });
    if !any_fullscreen_on_out {
        push_layers_at(
            &mut elements,
            renderer,
            output,
            Layer::Top,
            (0, 0).into(),
            scale,
        );
        push_snap_divider(&mut elements, state, output, out_origin, scale);
    }

    // Expanded output bounds (for shadows/titlebars) so off-monitor windows & desktop-slide animations
    // never bleed across monitor boundaries or waste GPU draw calls.
    let out_cull = Rectangle::new(
        (out_geo.loc.x - 64, out_geo.loc.y - 64).into(),
        (out_geo.size.w + 128, out_geo.size.h + 128).into(),
    );

    for (window, global_loc) in visible_windows {
        let win_bounds = Rectangle::new(global_loc, window.geometry().size);
        if !out_cull.overlaps(win_bounds) {
            continue;
        }
        let anim_off = state.animation_offset_for(&window);
        // Prevent horizontal desktop-switch animation from bleeding onto sibling outputs
        let anim_off = if state.outputs.len() > 1 && anim_off.x != 0 {
            let home_match = state
                .output_for_window(&window)
                .map(|o| o.name() == output.name())
                .unwrap_or(true);
            if !home_match {
                continue;
            }
            anim_off
        } else {
            anim_off
        };
        let local_loc = global_loc - out_origin + anim_off;
        let is_focused = focused_surface
            .as_ref()
            .and_then(|fs| window.toplevel().map(|t| t.wl_surface() == fs))
            .unwrap_or(false);

        let render_loc = (local_loc - window.geometry().loc).to_physical_precise_round(scale);
        let win_elems =
            window.render_elements::<VexelRenderElement>(renderer, render_loc, scale, 1.0);
        elements.extend(win_elems);

        push_window_chrome(
            &mut elements,
            renderer,
            state,
            &window,
            local_loc,
            local_pointer,
            is_focused,
            scale,
        );
    }

    push_layers_at(
        &mut elements,
        renderer,
        output,
        Layer::Bottom,
        (0, 0).into(),
        scale,
    );
    push_layers_at(
        &mut elements,
        renderer,
        output,
        Layer::Background,
        (0, 0).into(),
        scale,
    );
    push_wallpaper(
        &mut elements,
        renderer,
        state,
        (0, 0).into(),
        out_geo.size,
        scale,
    );

    elements
}

/// The surface a program shows of what is dragged; `origin` is the corner of what is drawn.
fn push_dnd_icon(
    elements: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    state: &VexelState,
    origin: Point<i32, Logical>,
    scale: Scale<f64>,
) {
    if let Some((surface, loc)) = state.dnd_icon_at() {
        let loc = (loc - origin.to_f64()).to_physical_precise_round(scale);
        let elems: Vec<VexelRenderElement> = render_elements_from_surface_tree(
            renderer,
            surface,
            loc,
            scale,
            1.0,
            Kind::Unspecified,
        );
        elements.extend(elems);
    }
}

/// Renders all simulated side-by-side outputs into the single nested winit canvas (global Space coords).
fn collect_nested_canvas_elements(
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    scale: Scale<f64>,
) -> Vec<VexelRenderElement> {
    let mut elements: Vec<VexelRenderElement> = Vec::new();
    let outputs = state.outputs.clone();

    if let Some(ref lock) = state.session_lock {
        for out in &outputs {
            if let Some(lock_surf) = lock.surfaces.get(&out.name()) {
                let origin = state.output_geometry_or_default(Some(out)).loc;
                let loc = origin.to_physical_precise_round(scale);
                let elems: Vec<VexelRenderElement> = render_elements_from_surface_tree(
                    renderer,
                    lock_surf.wl_surface(),
                    loc,
                    scale,
                    1.0,
                    Kind::Unspecified,
                );
                elements.extend(elems);
            }
        }
        return elements;
    }

    let focused_surface = state.seat.get_keyboard().and_then(|kb| kb.current_focus());

    push_dnd_icon(&mut elements, renderer, state, (0, 0).into(), scale);

    // 0. Alt+Tab / Super+Tab MRU Window Switcher (frontmost on active output!)
    if state.alt_tab.is_some() {
        if let Some(active_out) = state.active_output().or_else(|| state.primary_output()) {
            push_alt_tab_overlay(
                &mut elements,
                renderer,
                state,
                &active_out,
                (0, 0).into(),
                scale,
            );
        }
    }

    // 1. Overlay layers across all simulated monitors
    for out in &outputs {
        let origin = state.output_geometry_or_default(Some(out)).loc;
        push_layers_at(&mut elements, renderer, out, Layer::Overlay, origin, scale);
    }

    // 2. Live Aero-Snap preview on its target monitor
    if let Some((target_name, zone)) = state.snap_preview.clone() {
        if let Some(target_out) = state.output_by_name(&target_name) {
            push_snap_preview_at(
                &mut elements,
                state,
                &target_out,
                zone,
                (0, 0).into(),
                scale,
            );
        }
    }

    // 3. Top layers (each monitor's own bottom taskbar — hidden on outputs showing a fullscreen window!)
    let visible_windows: Vec<_> = state
        .space
        .elements()
        .rev()
        .filter(|w| state.window_is_visible(w))
        .filter_map(|w| state.space.element_location(w).map(|loc| (w.clone(), loc)))
        .collect();

    for out in &outputs {
        let out_geo = state.output_geometry_or_default(Some(out));
        let has_fs = visible_windows.iter().any(|(w, loc)| {
            state.window_is_fullscreen(w)
                && out_geo.overlaps(Rectangle::new(*loc, w.geometry().size))
        });
        if !has_fs {
            push_layers_at(&mut elements, renderer, out, Layer::Top, out_geo.loc, scale);
            push_snap_divider(&mut elements, state, out, (0, 0).into(), scale);
        }
    }

    // 4. All visible windows in global Space coords (can glide seamlessly across monitor seam!)

    let pointer = state.pointer_location;
    for (window, global_loc) in visible_windows {
        let anim_off = state.animation_offset_for(&window);
        let draw_loc = global_loc + anim_off;
        let is_focused = focused_surface
            .as_ref()
            .and_then(|fs| window.toplevel().map(|t| t.wl_surface() == fs))
            .unwrap_or(false);

        let render_loc = (draw_loc - window.geometry().loc).to_physical_precise_round(scale);
        let win_elems =
            window.render_elements::<VexelRenderElement>(renderer, render_loc, scale, 1.0);
        elements.extend(win_elems);

        push_window_chrome(
            &mut elements,
            renderer,
            state,
            &window,
            draw_loc,
            pointer,
            is_focused,
            scale,
        );
    }

    // 5. Visual monitor boundary seam when simulating 2+ outputs
    if outputs.len() > 1 {
        for (seam_idx, out) in outputs.iter().skip(1).enumerate() {
            let geo = state.output_geometry_or_default(Some(out));
            push_monitor_seam(&mut elements, state, seam_idx, geo.loc.x, geo.size.h, scale);
        }
    }

    // 6. Bottom & Background layers + per-output procedural Mockup wallpaper
    for out in &outputs {
        let geo = state.output_geometry_or_default(Some(out));
        push_layers_at(&mut elements, renderer, out, Layer::Bottom, geo.loc, scale);
        push_layers_at(
            &mut elements,
            renderer,
            out,
            Layer::Background,
            geo.loc,
            scale,
        );
        push_wallpaper(&mut elements, renderer, state, geo.loc, geo.size, scale);
    }

    elements
}

/// Winit renders all virtual outputs into one host window. Only copy the selected output,
/// in framebuffer coordinates (the OpenGL origin is at the bottom left).
fn nested_capture_region(
    output: Rectangle<i32, Logical>,
    scale: f64,
    canvas: Size<i32, Physical>,
) -> Option<Rectangle<i32, Buffer>> {
    let region = output
        .to_physical_precise_round(scale)
        .intersection(Rectangle::from_size(canvas))?;
    let y = canvas.h - region.loc.y - region.size.h;
    Some(Rectangle::new(
        (region.loc.x, y).into(),
        (region.size.w, region.size.h).into(),
    ))
}

fn slice_output_modes(total: Size<i32, smithay::utils::Physical>, count: usize) -> Vec<Mode> {
    let base_w = total.w / count as i32;
    (0..count)
        .map(|i| {
            let w = if i + 1 == count {
                total.w - base_w * (count as i32 - 1)
            } else {
                base_w
            };
            Mode {
                size: Size::from((w.max(320), total.h.max(240))),
                refresh: 60_000,
            }
        })
        .collect()
}

pub fn run_winit_backend(
    event_loop: &mut EventLoop<'static, VexelState>,
    state: &mut VexelState,
    output_count: u8,
) -> Result<(), String> {
    let count = output_count.clamp(1, 3) as usize;
    let init_w = if count >= 2 { 2000 } else { 1600 };
    let title = if count >= 2 {
        format!("VEXEL DE — Dual-Monitor Nested ({count} Outputs)")
    } else {
        "VEXEL DE — Wayland Compositor".to_string()
    };

    let attrs = WindowAttributes::default()
        .with_title(title)
        .with_inner_size(LogicalSize::new(init_w, 960));
    let (mut backend, mut winit_evt_loop) = winit::init_from_attributes::<GlesRenderer>(attrs)
        .map_err(|e| format!("failed to initialize winit backend: {e:?}"))?;

    // Advertise zwp-linux-dmabuf-v1 for GPU-accelerated Wayland clients
    {
        let dmabuf_formats = backend.renderer().dmabuf_formats();
        let format_count = dmabuf_formats.iter().count();
        let dmabuf_global = state
            .dmabuf_state
            .create_global::<VexelState>(&state.display_handle, dmabuf_formats);
        state.dmabuf_global = Some(dmabuf_global);
        info!(
            formats = format_count,
            "advertised zwp-linux-dmabuf-v1 global (winit)"
        );
    }

    std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);

    let initial_size = backend.window_size();
    let initial_scale = state.output_scale_f64();
    let modes = slice_output_modes(initial_size, count);

    let mut _output_globals = Vec::new();
    for (idx, mode) in modes.into_iter().enumerate() {
        let output = Output::new(
            format!("winit-{idx}"),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "VEXEL".into(),
                model: format!("Nested Monitor {}", idx + 1),
            },
        );
        let global = output.create_global::<VexelState>(&state.display_handle);
        _output_globals.push(global);

        output.change_current_state(
            Some(mode),
            Some(Transform::Flipped180),
            Some(smithay::output::Scale::Fractional(initial_scale)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.outputs.push(output);
    }

    state.relayout_outputs();
    state.spawn_shell_if_enabled();

    let mut tracked_size = initial_size;
    let mut tracked_scale = initial_scale;
    // The host draws the pointer; this one is only for captures that show it.
    let mut cursor_atlas = CursorAtlas::new();
    let mut damage_tracker = OutputDamageTracker::new(
        tracked_size,
        Scale::from(tracked_scale),
        Transform::Flipped180,
    );

    info!(
        width = initial_size.w,
        height = initial_size.h,
        outputs = count,
        "winit nested backend initialized"
    );

    let mut running = true;
    let mut last_rendered_gen: u64 = 0;
    let mut last_frame_sent = std::time::Instant::now() - Duration::from_millis(16);
    while running && !state.should_exit {
        let mut force_redraw = false;
        let status = winit_evt_loop.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                let new_modes = slice_output_modes(size, state.outputs.len());
                for (output, mode) in state.outputs.iter().zip(new_modes) {
                    output.change_current_state(Some(mode), None, None, None);
                    output.set_preferred(mode);
                }
                state.relayout_outputs();
                // Maximized and snapped windows follow the new size, floating ones stay
                // reachable (as after a mode change on real hardware).
                state.clamp_windows_to_outputs();
                state.mark_dirty();
                force_redraw = true;
            }
            WinitEvent::Input(input_event) => process_input_event(state, input_event),
            WinitEvent::CloseRequested => {
                info!("winit window closed — shutting down vexel-wm");
                running = false;
                state.request_exit();
            }
            WinitEvent::Focus(false) => {
                release_all_pressed_keys(state);
            }
            WinitEvent::Redraw => {
                force_redraw = true;
            }
            WinitEvent::Focus(true) => {}
        });

        if matches!(status, PumpStatus::Exit(_)) || !running {
            break;
        }

        for pass in 0..4 {
            let gen_before = state.damage_generation;
            let _ = state.display_handle.flush_clients();
            if let Err(err) = event_loop.dispatch(Some(Duration::ZERO), state) {
                error!(error = %err, "calloop dispatch error");
                running = false;
                break;
            }
            if state.should_exit {
                running = false;
                break;
            }
            let _ = state.display_handle.flush_clients();
            if pass > 0 && state.damage_generation == gen_before {
                break;
            }
        }
        if !running {
            break;
        }

        let size = backend.window_size();
        let cur_scale = state
            .primary_output()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or_else(|| state.output_scale_f64());
        if size != tracked_size || (cur_scale - tracked_scale).abs() > 1e-4 {
            tracked_size = size;
            tracked_scale = cur_scale;
            damage_tracker = OutputDamageTracker::new(
                tracked_size,
                Scale::from(tracked_scale),
                Transform::Flipped180,
            );
            force_redraw = true;
        }

        let animating = state.prune_finished_animations();
        fulfill_image_captures(backend.renderer(), state, &mut cursor_atlas, animating);
        let needs_render = force_redraw
            || state.damage_generation != last_rendered_gen
            || animating
            || state.pending_screenshot.is_some()
            || state.pending_screencopies.iter().any(|r| !r.send_damage);

        if needs_render {
            let render_gen = state.damage_generation;
            let clear_color = state.bg_clear_color();

            if state.alt_tab.is_some() {
                capture_missing_alt_tab_thumbs(backend.renderer(), state);
            }
            // Taskbar hover previews request single thumbnails outside Alt+Tab.
            fulfill_pending_window_thumb(backend.renderer(), state);

            let mut submitted_damage: Option<Vec<Rectangle<i32, smithay::utils::Physical>>> = None;
            {
                let age = if force_redraw {
                    0
                } else {
                    backend.buffer_age().unwrap_or(0)
                };
                match backend.bind() {
                    Ok((renderer, mut framebuffer)) => {
                        let elements =
                            collect_nested_canvas_elements(renderer, state, Scale::from(cur_scale));
                        match damage_tracker.render_output(
                            renderer,
                            &mut framebuffer,
                            age,
                            &elements,
                            clear_color,
                        ) {
                            Ok(render_res) => {
                                submitted_damage = render_res.damage.map(|d| d.to_vec());
                                if let Some(shot_path) = state.pending_screenshot.take() {
                                    let target = state
                                        .pending_screenshot_output
                                        .take()
                                        .and_then(|name| state.output_by_name(&name))
                                        .or_else(|| state.primary_output());
                                    if let Some(region) = target
                                        .and_then(|out| state.space.output_geometry(&out))
                                        .and_then(|geo| nested_capture_region(geo, cur_scale, size))
                                    {
                                        save_raw_framebuffer(
                                            renderer,
                                            &framebuffer,
                                            region,
                                            true,
                                            &shot_path,
                                        );
                                    }
                                }
                                if !state.pending_screencopies.is_empty() {
                                    let mut sc_reqs =
                                        std::mem::take(&mut state.pending_screencopies);
                                    for req in &mut sc_reqs {
                                        if let Some(out) = state.output_by_name(&req.output_name) {
                                            let out_loc: Point<i32, _> = state
                                                .output_geometry_or_default(Some(&out))
                                                .loc
                                                .to_physical_precise_round(Scale::from(cur_scale));
                                            req.region_phys.loc.x += out_loc.x;
                                            req.region_phys.loc.y += out_loc.y;
                                        }
                                    }
                                    fulfill_screencopies_from_framebuffer(
                                        renderer,
                                        &framebuffer,
                                        size,
                                        true,
                                        sc_reqs,
                                    );
                                }
                            }
                            Err(err) => {
                                error!(error = ?err, "render_output failed");
                            }
                        }
                    }
                    Err(err) => {
                        error!(error = ?err, "backend.bind failed");
                    }
                }
            }

            last_rendered_gen = render_gen;

            if force_redraw {
                let full_damage = Rectangle::from_size(size);
                if let Err(err) = backend.submit(Some(&[full_damage])) {
                    error!(error = ?err, "backend.submit failed");
                }
            } else if let Some(dmg) = submitted_damage.as_deref() {
                if !dmg.is_empty() {
                    if let Err(err) = backend.submit(Some(dmg)) {
                        error!(error = ?err, "backend.submit failed");
                    }
                }
            }

            let elapsed = state.start_time.elapsed();
            for output in &state.outputs {
                crate::drm::send_lock_surface_frames(state, output, elapsed);
                crate::drm::send_dnd_icon_frames(state, output, elapsed);
                let out_geo = state.output_geometry_or_default(Some(output));
                state.space.elements().for_each(|window| {
                    if !state.window_is_visible(window) {
                        window.send_frame(
                            output,
                            elapsed,
                            Some(crate::drm::HIDDEN_FRAME_THROTTLE),
                            |_, _| None,
                        );
                        return;
                    }
                    let overlaps = state
                        .space
                        .element_bbox(window)
                        .map(|b| b.overlaps(out_geo))
                        .unwrap_or(true);
                    if overlaps {
                        window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                            Some(output.clone())
                        });
                    }
                });
                let map = layer_map_for_output(output);
                for layer in map.layers() {
                    layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                        Some(output.clone())
                    });
                }
            }
            last_frame_sent = std::time::Instant::now();
        } else if last_frame_sent.elapsed() >= Duration::from_millis(50) {
            let elapsed = state.start_time.elapsed();
            for output in &state.outputs {
                crate::drm::send_lock_surface_frames(state, output, elapsed);
                crate::drm::send_dnd_icon_frames(state, output, elapsed);
                let out_geo = state.output_geometry_or_default(Some(output));
                state.space.elements().for_each(|window| {
                    if !state.window_is_visible(window) {
                        window.send_frame(
                            output,
                            elapsed,
                            Some(crate::drm::HIDDEN_FRAME_THROTTLE),
                            |_, _| None,
                        );
                        return;
                    }
                    let overlaps = state
                        .space
                        .element_bbox(window)
                        .map(|b| b.overlaps(out_geo))
                        .unwrap_or(true);
                    if overlaps {
                        window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                            Some(output.clone())
                        });
                    }
                });
                let map = layer_map_for_output(output);
                for layer in map.layers() {
                    layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| {
                        Some(output.clone())
                    });
                }
            }
            last_frame_sent = std::time::Instant::now();
        }

        state.reap_children();
        state.check_session_daemons();
        state.check_idle_lock();
        state.space.refresh();
        state.popups.cleanup();

        let _ = state.display_handle.flush_clients();
        let sleep_ms = if animating { 8 } else { 16 };
        if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(sleep_ms)), state) {
            error!(error = %err, "calloop dispatch error");
            break;
        }
        let _ = state.display_handle.flush_clients();
    }

    Ok(())
}

/// Saves a rendered GLES framebuffer as an atomic VXSH file.
fn save_raw_framebuffer(
    renderer: &mut GlesRenderer,
    framebuffer: &GlesTarget<'_>,
    region: Rectangle<i32, Buffer>,
    flip_y: bool,
    path: &Path,
) {
    let w = region.size.w as u32;
    let h = region.size.h as u32;
    let mapping = match renderer.copy_framebuffer(framebuffer, region, Fourcc::Abgr8888) {
        Ok(m) => m,
        Err(err) => {
            error!(error = ?err, "screenshot copy_framebuffer failed");
            return;
        }
    };
    let pixels = match renderer.map_texture(&mapping) {
        Ok(p) => p,
        Err(err) => {
            error!(error = ?err, "screenshot map_texture failed");
            return;
        }
    };

    if let Err(err) = crate::frame_dump::write_vxsh(path, w, h, pixels, flip_y) {
        error!(error = %err, path = %path.display(), "failed to save screenshot");
    } else {
        info!(path = %path.display(), width = w, height = h, "captured screen frame");
    }
}

/// Renders an output's elements to an offscreen GLES renderbuffer and saves a raw RGBA frame (DRM/KMS).
pub fn capture_offscreen_elements(
    renderer: &mut GlesRenderer,
    size: Size<i32, smithay::utils::Physical>,
    scale: Scale<f64>,
    elements: &[VexelRenderElement],
    clear_color: [f32; 4],
    path: &Path,
) {
    let mut rbuf: GlesRenderbuffer = match Offscreen::<GlesRenderbuffer>::create_buffer(
        renderer,
        Fourcc::Abgr8888,
        (size.w, size.h).into(),
    ) {
        Ok(b) => b,
        Err(err) => {
            error!(error = ?err, "offscreen screenshot buffer creation failed");
            return;
        }
    };
    let mut fb = match renderer.bind(&mut rbuf) {
        Ok(fb) => fb,
        Err(err) => {
            error!(error = ?err, "offscreen screenshot bind failed");
            return;
        }
    };
    let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    if let Err(err) = tracker.render_output(renderer, &mut fb, 0, elements, clear_color) {
        error!(error = ?err, "offscreen screenshot render failed");
        return;
    }
    let region = Rectangle::from_size((size.w, size.h).into());
    save_raw_framebuffer(renderer, &fb, region, false, path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_capture_includes_only_the_requested_monitor_at_fractional_scale() {
        let canvas = (2400, 1200).into();
        let monitor = |x, y| Rectangle::new((x, y).into(), (960, 800).into());
        assert_eq!(
            nested_capture_region(monitor(960, 40), 1.25, canvas),
            Some(Rectangle::new((1200, 150).into(), (1200, 1000).into()))
        );
        assert_eq!(
            nested_capture_region(monitor(-160, 240), 1.25, canvas),
            Some(Rectangle::new((0, 0).into(), (1000, 900).into()))
        );
        assert_eq!(nested_capture_region(monitor(2000, 0), 1.25, canvas), None);
    }
}
