use std::time::Duration;

use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::AsRenderElements,
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        winit::{
            dpi::LogicalSize,
            platform::pump_events::PumpStatus,
            window::WindowAttributes,
        },
    },
    utils::{Rectangle, Scale, Transform},
    wayland::shell::wlr_layer::Layer,
};
use tracing::{error, info};

use crate::decorations::{push_snap_preview, push_window_chrome, VexelRenderElement};
use crate::input::process_input_event;
use crate::state::VexelState;

fn push_layers(
    elements: &mut Vec<VexelRenderElement>,
    renderer: &mut GlesRenderer,
    output: &Output,
    layer_kind: Layer,
    scale: Scale<f64>,
) {
    let map = layer_map_for_output(output);
    for layer in map.layers_on(layer_kind).rev() {
        if let Some(geo) = map.layer_geometry(layer) {
            let loc = geo.loc.to_physical_precise_round(scale);
            let elems = layer.render_elements::<VexelRenderElement>(renderer, loc, scale, 1.0);
            elements.extend(elems);
        }
    }
}

pub fn run_winit_backend(
    event_loop: &mut EventLoop<'static, VexelState>,
    state: &mut VexelState,
) -> Result<(), String> {
    let attrs = WindowAttributes::default()
        .with_title("VEXEL DE — Wayland Compositor")
        .with_inner_size(LogicalSize::new(1600, 960));
    let (mut backend, mut winit_evt_loop) = winit::init_from_attributes::<GlesRenderer>(attrs)
        .map_err(|e| format!("failed to initialize winit backend: {e:?}"))?;

    std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);

    let initial_size = backend.window_size();
    let mode = Mode {
        size: initial_size,
        refresh: 60_000,
    };

    let output = Output::new(
        "winit-0".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "VEXEL".into(),
            model: "Nested Winit".into(),
        },
    );
    let _global = output.create_global::<VexelState>(&state.display_handle);
    let initial_scale = state.output_scale_f64();
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(smithay::output::Scale::Fractional(initial_scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    state.space.map_output(&output, (0, 0));
    state.output = Some(output.clone());
    state.output_size = state
        .space
        .output_geometry(&output)
        .map(|g| g.size)
        .unwrap_or_else(|| (initial_size.w, initial_size.h).into());

    state.spawn_shell_if_enabled();

    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    info!(
        width = initial_size.w,
        height = initial_size.h,
        "winit nested backend initialized"
    );

    let mut running = true;
    while running {
        let status = winit_evt_loop.dispatch_new_events(|event| match event {
            WinitEvent::Resized { size, .. } => {
                let new_mode = Mode {
                    size,
                    refresh: 60_000,
                };
                output.change_current_state(Some(new_mode), None, None, None);
                output.set_preferred(new_mode);
                state.output_size = state
                    .space
                    .output_geometry(&output)
                    .map(|g| g.size)
                    .unwrap_or_else(|| (size.w, size.h).into());
                let mut map = layer_map_for_output(&output);
                map.arrange();
                for layer in map.layers() {
                    layer.layer_surface().send_pending_configure();
                }
            }
            WinitEvent::Input(input_event) => process_input_event(state, input_event),
            WinitEvent::CloseRequested => {
                info!("winit window closed — shutting down vexel-wm");
                running = false;
                state.loop_signal.stop();
            }
            WinitEvent::Focus(_) | WinitEvent::Redraw => {}
        });

        if matches!(status, PumpStatus::Exit(_)) || !running {
            break;
        }

        // Drain pending Wayland/IPC roundtrips immediately before rendering
        for _ in 0..16 {
            let _ = state.display_handle.flush_clients();
            if let Err(err) = event_loop.dispatch(Some(Duration::ZERO), state) {
                error!(error = %err, "calloop dispatch error");
                running = false;
                break;
            }
            let _ = state.display_handle.flush_clients();
        }
        if !running {
            break;
        }

        // Render front-to-back:
        // Overlay layers -> Snap preview -> Top layers (Taskbar) -> Windows + SSD -> Bottom/Bg layers
        let size = backend.window_size();
        let damage = Rectangle::from_size(size);
        let clear_color = state.bg_clear_color();
        let focused_surface = state.seat.get_keyboard().and_then(|kb| kb.current_focus());

        {
            match backend.bind() {
                Ok((renderer, mut framebuffer)) => {
                    let mut elements: Vec<VexelRenderElement> = Vec::new();
                    let scale = Scale::from(output.current_scale().fractional_scale());

                    push_layers(&mut elements, renderer, &output, Layer::Overlay, scale);

                    if let Some(zone) = state.snap_preview {
                        push_snap_preview(&mut elements, state, zone, scale);
                    }

                    push_layers(&mut elements, renderer, &output, Layer::Top, scale);

                    let visible_windows: Vec<_> = state
                        .space
                        .elements()
                        .rev()
                        .filter(|w| !state.window_is_minimized(w))
                        .filter_map(|w| state.space.element_location(w).map(|loc| (w.clone(), loc)))
                        .collect();

                    for (window, loc) in visible_windows {
                        let is_focused = focused_surface
                            .as_ref()
                            .and_then(|fs| window.toplevel().map(|t| t.wl_surface() == fs))
                            .unwrap_or(false);

                        let render_loc = (loc - window.geometry().loc).to_physical_precise_round(scale);
                        let win_elems = window.render_elements::<VexelRenderElement>(
                            renderer,
                            render_loc,
                            scale,
                            1.0,
                        );
                        elements.extend(win_elems);

                        push_window_chrome(&mut elements, renderer, state, &window, loc, is_focused, scale);
                    }

                    push_layers(&mut elements, renderer, &output, Layer::Bottom, scale);
                    push_layers(&mut elements, renderer, &output, Layer::Background, scale);

                    if let Err(err) = damage_tracker.render_output(
                        renderer,
                        &mut framebuffer,
                        0,
                        &elements,
                        clear_color,
                    ) {
                        error!(error = ?err, "render_output failed");
                    }
                }
                Err(err) => {
                    error!(error = ?err, "backend.bind failed");
                }
            }
        }

        if let Err(err) = backend.submit(Some(&[damage])) {
            error!(error = ?err, "backend.submit failed");
        }

        // Send frame callbacks to windows and layer-shell surfaces
        let elapsed = state.start_time.elapsed();
        state.space.elements().for_each(|window| {
            window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
        });
        {
            let map = layer_map_for_output(&output);
            for layer in map.layers() {
                layer.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
            }
        }
        state.space.refresh();
        state.popups.cleanup();

        let _ = state.display_handle.flush_clients();
        if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(4)), state) {
            error!(error = %err, "calloop dispatch error");
            break;
        }
        let _ = state.display_handle.flush_clients();
    }

    Ok(())
}
