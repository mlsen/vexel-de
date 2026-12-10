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
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        winit::platform::pump_events::PumpStatus,
    },
    utils::{Rectangle, Scale, Transform},
};
use tracing::{error, info};

use crate::decorations::{push_snap_preview, push_window_chrome, VexelRenderElement};
use crate::input::process_input_event;
use crate::state::VexelState;

pub fn run_winit_backend(
    event_loop: &mut EventLoop<'static, VexelState>,
    state: &mut VexelState,
) -> Result<(), String> {
    let (mut backend, mut winit_evt_loop) = winit::init::<GlesRenderer>()
        .map_err(|e| format!("failed to initialize winit backend: {e:?}"))?;

    // Safe to export WAYLAND_DISPLAY now that winit has already connected to the host display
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
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);

    state.space.map_output(&output, (0, 0));
    state.output = Some(output.clone());
    state.output_size = (initial_size.w, initial_size.h).into();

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
                state.output_size = (size.w, size.h).into();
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

        // Drain pending Wayland/IPC roundtrips immediately before rendering so new clients
        // (like `foot`) complete their startup handshake without waiting 1 frame per roundtrip!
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

        // Render front-to-back: Snap preview -> Windows (surface + SSD chrome per window in Z-order)
        let size = backend.window_size();
        let damage = Rectangle::from_size(size);
        let clear_color = state.bg_clear_color();
        let focused_surface = state.seat.get_keyboard().and_then(|kb| kb.current_focus());

        {
            match backend.bind() {
                Ok((renderer, mut framebuffer)) => {
                    let mut elements: Vec<VexelRenderElement> = Vec::new();

                    if let Some(zone) = state.snap_preview {
                        push_snap_preview(&mut elements, state, zone);
                    }

                    let scale = Scale::from(1.0);
                    for window in state.space.elements().rev() {
                        let Some(loc) = state.space.element_location(window) else {
                            continue;
                        };
                        let is_focused = focused_surface
                            .as_ref()
                            .and_then(|fs| window.toplevel().map(|t| t.wl_surface() == fs))
                            .unwrap_or(false);

                        // Client surface elements (above its own border/titlebar)
                        let render_loc = (loc - window.geometry().loc).to_physical_precise_round(scale);
                        let win_elems = window.render_elements::<VexelRenderElement>(
                            renderer,
                            render_loc,
                            scale,
                            1.0,
                        );
                        elements.extend(win_elems);

                        // VEXEL SSD titlebar & crisp focus border for this window
                        push_window_chrome(&mut elements, state, window, loc, is_focused);
                    }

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

        // Send frame callbacks to clients
        let elapsed = state.start_time.elapsed();
        state.space.elements().for_each(|window| {
            window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
        });
        state.space.refresh();
        state.popups.cleanup();

        // Short wait + immediate flush so Wayland replies leave the socket right away
        let _ = state.display_handle.flush_clients();
        if let Err(err) = event_loop.dispatch(Some(Duration::from_millis(4)), state) {
            error!(error = %err, "calloop dispatch error");
            break;
        }
        let _ = state.display_handle.flush_clients();
    }

    Ok(())
}
