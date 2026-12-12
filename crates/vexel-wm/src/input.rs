use std::time::{Duration, Instant};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, Focus, GrabStartData as PointerGrabStartData,
            MotionEvent,
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
};
use tracing::{info, warn};
use vexel_protocol::{BindAction, Modifiers, SnapZone};

use crate::cursors::cursor_icon_for_resize_edges;
use crate::decorations::{hit_test, HitResult};
use crate::grabs::{MoveSurfaceGrab, ResizeSurfaceGrab, SnapDividerGrab};
use crate::state::{TitlebarBtn, VexelState};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(350);

pub fn process_input_event<I: InputBackend>(state: &mut VexelState, event: InputEvent<I>) {
    state.mark_dirty();
    state.touch_activity();
    match event {
        InputEvent::Keyboard { event, .. } => handle_keyboard::<I>(state, event),
        InputEvent::PointerMotion { event, .. } => handle_pointer_motion::<I>(state, event),
        InputEvent::PointerMotionAbsolute { event, .. } => handle_pointer_motion_abs::<I>(state, event),
        InputEvent::PointerButton { event, .. } => handle_pointer_button::<I>(state, event),
        InputEvent::PointerAxis { event, .. } => handle_pointer_axis::<I>(state, event),
        _ => {}
    }
}

fn mods_match(want: Modifiers, got: &ModifiersState) -> bool {
    want.super_key == got.logo
        && want.alt == got.alt
        && want.ctrl == got.ctrl
        && want.shift == got.shift
}

fn key_name_to_sym(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "left" => Some(keysyms::KEY_Left),
        "right" => Some(keysyms::KEY_Right),
        "up" => Some(keysyms::KEY_Up),
        "down" => Some(keysyms::KEY_Down),
        "return" | "enter" => Some(keysyms::KEY_Return),
        "space" => Some(keysyms::KEY_space),
        "tab" => Some(keysyms::KEY_Tab),
        "escape" | "esc" => Some(keysyms::KEY_Escape),
        "print" | "sys_req" => Some(keysyms::KEY_Print),
        "f1" => Some(keysyms::KEY_F1),
        "f2" => Some(keysyms::KEY_F2),
        "f3" => Some(keysyms::KEY_F3),
        "f4" => Some(keysyms::KEY_F4),
        "f5" => Some(keysyms::KEY_F5),
        "f6" => Some(keysyms::KEY_F6),
        "f7" => Some(keysyms::KEY_F7),
        "f8" => Some(keysyms::KEY_F8),
        "f9" => Some(keysyms::KEY_F9),
        "f10" => Some(keysyms::KEY_F10),
        "f11" => Some(keysyms::KEY_F11),
        "f12" => Some(keysyms::KEY_F12),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_lowercase() || b.is_ascii_digit() {
                Some(b as u32)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn sym_matches(want_key: &str, sym: u32) -> bool {
    let Some(target) = key_name_to_sym(want_key) else {
        return false;
    };
    if sym == target {
        return true;
    }
    // Match uppercase ASCII keysym when Shift is held (e.g. Super+Shift+r -> 'R')
    if (b'a' as u32..=b'z' as u32).contains(&target) && sym == target - 32 {
        return true;
    }
    false
}

fn handle_keyboard<I: InputBackend>(state: &mut VexelState, event: I::KeyboardKeyEvent) {
    let serial = SERIAL_COUNTER.next_serial();
    let time = Event::time_msec(&event);
    let keycode = event.key_code();
    let key_state = event.state();

    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };

    if key_state == KeyState::Pressed {
        if !state.pressed_keys.contains(&keycode) {
            state.pressed_keys.push(keycode);
        }
    } else {
        state.pressed_keys.retain(|&k| k != keycode);
    }

    let mut matched_action: Option<BindAction> = None;
    let mut alt_tab_step: Option<(bool, bool)> = None; // (reverse, hold_logo)
    let mut alt_tab_commit = false;
    let mut alt_tab_cancel = false;
    let mut super_tap_fire = false;
    let mut osd_cmd: Option<&'static str> = None;

    keyboard.input::<(), _>(state, keycode, key_state, serial, time, |state, modifiers, handle| {
        state.modifiers_logo = modifiers.logo;
        state.modifiers_alt = modifiers.alt;

        let raw_sym = handle.modified_sym().raw();
        if key_state == KeyState::Pressed
            && (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&raw_sym)
        {
            let vt = (raw_sym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32;
            info!(vt, "queued VT switch via Ctrl+Alt+F{}", vt);
            state.pending_vt_switch = Some(vt);
            return FilterResult::Intercept(());
        }

        if !state.is_screen_locked() {
            let sym = raw_sym;
            let is_super_key = sym == keysyms::KEY_Super_L || sym == keysyms::KEY_Super_R;

            if key_state == KeyState::Pressed {
                if is_super_key
                    && !modifiers.alt
                    && !modifiers.ctrl
                    && !modifiers.shift
                    && state.pressed_keys.len() <= 1
                {
                    state.super_tap_armed = true;
                    state.super_tap_pressed_at = Some(Instant::now());
                } else {
                    state.super_tap_armed = false;
                    state.super_tap_pressed_at = None;
                }
            } else if is_super_key {
                let quick_tap = state
                    .super_tap_pressed_at
                    .map(|t| t.elapsed() <= Duration::from_millis(450))
                    .unwrap_or(false);
                if state.super_tap_armed && quick_tap && state.alt_tab.is_none() {
                    super_tap_fire = true;
                }
                state.super_tap_armed = false;
                state.super_tap_pressed_at = None;
            }

            // Commit Alt+Tab / Super+Tab as soon as the held modifier key is released!
            if key_state == KeyState::Released {
                if let Some(ref at) = state.alt_tab {
                    let mod_released = if at.hold_logo {
                        !modifiers.logo
                    } else {
                        !modifiers.alt
                    };
                    if mod_released {
                        alt_tab_commit = true;
                        return FilterResult::Intercept(());
                    }
                }
            }

            if key_state == KeyState::Pressed {
                // Hardware media & brightness keys -> instant OSD pill in vexel-shell
                match sym {
                    keysyms::KEY_XF86AudioRaiseVolume => {
                        osd_cmd = Some("osd vol_up");
                        return FilterResult::Intercept(());
                    }
                    keysyms::KEY_XF86AudioLowerVolume => {
                        osd_cmd = Some("osd vol_down");
                        return FilterResult::Intercept(());
                    }
                    keysyms::KEY_XF86AudioMute => {
                        osd_cmd = Some("osd vol_mute");
                        return FilterResult::Intercept(());
                    }
                    keysyms::KEY_XF86MonBrightnessUp => {
                        osd_cmd = Some("osd bright_up");
                        return FilterResult::Intercept(());
                    }
                    keysyms::KEY_XF86MonBrightnessDown => {
                        osd_cmd = Some("osd bright_down");
                        return FilterResult::Intercept(());
                    }
                    _ => {}
                }

                // Start or step Alt+Tab / Super+Tab MRU window switcher
                if (modifiers.alt || modifiers.logo)
                    && !modifiers.ctrl
                    && (sym == keysyms::KEY_Tab || sym == keysyms::KEY_ISO_Left_Tab)
                {
                    let reverse = modifiers.shift || sym == keysyms::KEY_ISO_Left_Tab;
                    let hold_logo = modifiers.logo && !modifiers.alt;
                    alt_tab_step = Some((reverse, hold_logo));
                    return FilterResult::Intercept(());
                }

                // While Alt+Tab overlay is open, arrows / Esc / Enter control it cleanly
                if let Some(ref at) = state.alt_tab {
                    let hold_logo = at.hold_logo;
                    match sym {
                        keysyms::KEY_Escape => {
                            alt_tab_cancel = true;
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                            alt_tab_commit = true;
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_Left | keysyms::KEY_Up => {
                            alt_tab_step = Some((true, hold_logo));
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_Right | keysyms::KEY_Down => {
                            alt_tab_step = Some((false, hold_logo));
                            return FilterResult::Intercept(());
                        }
                        _ => {}
                    }
                }

                for bind in &state.config.keybinds {
                    if mods_match(bind.mods, modifiers) && sym_matches(&bind.key, sym) {
                        matched_action = Some(bind.action.clone());
                        return FilterResult::Intercept(());
                    }
                }
            }
        }
        FilterResult::Forward
    });

    if let Some(cmd) = osd_cmd {
        state.notify_shell(cmd);
    } else if alt_tab_cancel {
        state.cancel_alt_tab();
    } else if alt_tab_commit {
        state.commit_alt_tab(serial);
    } else if let Some((reverse, hold_logo)) = alt_tab_step {
        state.open_or_step_alt_tab(reverse, hold_logo);
    } else if let Some(action) = matched_action {
        execute_bind_action(state, action);
    } else if super_tap_fire {
        state.notify_shell("toggle_start");
    }
}

/// Releases all held keys (especially Alt/Super modifiers!) when the nested winit host window
/// loses focus, preventing stuck modifiers that hijack Enter or block terminal typing.
pub fn release_all_pressed_keys(state: &mut VexelState) {
    state.cancel_alt_tab();
    let keys = std::mem::take(&mut state.pressed_keys);
    if keys.is_empty() {
        state.modifiers_logo = false;
        state.modifiers_alt = false;
        return;
    }
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    let time = state.start_time.elapsed().as_millis() as u32;
    for keycode in keys {
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.input::<(), _>(state, keycode, KeyState::Released, serial, time, |state, modifiers, _| {
            state.modifiers_logo = modifiers.logo;
            state.modifiers_alt = modifiers.alt;
            FilterResult::Forward
        });
    }
    state.modifiers_logo = false;
    state.modifiers_alt = false;
}

fn execute_bind_action(state: &mut VexelState, action: BindAction) {
    match action {
        BindAction::Spawn(cmd) => state.spawn_command(&cmd),
        BindAction::Snap(zone) => {
            if let Some(win) = state.focused_window() {
                state.snap_window(&win, zone);
            }
        }
        BindAction::ToggleMaximize => {
            if let Some(win) = state.focused_window() {
                state.snap_window(&win, SnapZone::Maximize);
            }
        }
        BindAction::ToggleLauncher => state.notify_shell("toggle_launcher"),
        BindAction::ToggleStartMenu => state.notify_shell("toggle_start"),
        BindAction::CloseFocused => state.close_focused(),
        BindAction::SetTheme(name) => {
            if let Err(err) = state.load_theme(&name) {
                warn!(error = %err, "failed to switch theme via keybind");
            } else {
                info!(theme = %name, "switched theme via keybind");
            }
        }
        BindAction::SetScale(scale) => {
            if scale.is_finite() && (0.5..=3.0).contains(&scale) {
                state.apply_output_scale(scale);
                info!(scale, "updated fractional output & UI scale via keybind");
            }
        }
        BindAction::SwitchDesktop(d) => state.switch_desktop(d),
        BindAction::MoveWindowToDesktop(d) => {
            if let Some(win) = state.focused_window() {
                state.move_window_to_desktop(&win, d);
            }
        }
        BindAction::SwitchDesktopDelta(delta) => state.switch_desktop_delta(delta),
        BindAction::ToggleSticky => {
            if let Some(win) = state.focused_window() {
                state.toggle_window_sticky(&win);
            }
        }
        BindAction::SwitchKeyboardLayout => {
            state.switch_keyboard_layout();
        }
        BindAction::Reload => {
            if let Err(err) = state.reload_config_and_theme() {
                warn!(error = %err, "reload keybind failed");
            }
        }
    }
}

fn update_pointer_hover(state: &mut VexelState, pos: Point<f64, Logical>, serial: smithay::utils::Serial) {
    if state
        .seat
        .get_pointer()
        .map(|p| p.is_grabbed())
        .unwrap_or(false)
    {
        return;
    }

    if state
        .layer_surface_under(
            pos,
            &[
                smithay::wayland::shell::wlr_layer::Layer::Overlay,
                smithay::wayland::shell::wlr_layer::Layer::Top,
            ],
        )
        .is_some()
    {
        state.wm_cursor_override = None;
        state.snap_divider_hovered = None;
        return;
    }

    match hit_test(state, pos) {
        Some(HitResult::SnapDivider { output_name }) => {
            state.wm_cursor_override = Some(CursorIcon::EwResize);
            state.snap_divider_hovered = Some(output_name);
        }
        Some(HitResult::Resize { edges, .. }) => {
            state.wm_cursor_override = Some(cursor_icon_for_resize_edges(edges));
            state.snap_divider_hovered = None;
        }
        Some(HitResult::CloseButton(_) | HitResult::MaximizeButton(_) | HitResult::MinimizeButton(_)) => {
            state.wm_cursor_override = Some(CursorIcon::Pointer);
            state.snap_divider_hovered = None;
        }
        Some(HitResult::Titlebar(_)) => {
            state.wm_cursor_override = Some(CursorIcon::Default);
            state.snap_divider_hovered = None;
        }
        Some(HitResult::Client(window)) => {
            state.wm_cursor_override = None;
            state.snap_divider_hovered = None;
            if state.config.focus_follows_mouse
                && state.focused_window().as_ref() != Some(&window)
            {
                state.focus_window(&window, serial);
            }
        }
        None => {
            state.wm_cursor_override = None;
            state.snap_divider_hovered = None;
        }
    }
}

fn handle_pointer_motion<I: InputBackend>(state: &mut VexelState, event: I::PointerMotionEvent) {
    let mut total_w = 0.0_f64;
    let mut total_h = 0.0_f64;
    for o in &state.outputs {
        if let Some(g) = state.space.output_geometry(o) {
            total_w = total_w.max((g.loc.x + g.size.w) as f64);
            total_h = total_h.max((g.loc.y + g.size.h) as f64);
        }
    }
    if total_w <= 0.0 || total_h <= 0.0 {
        return;
    }

    let mut pos = state.pointer_location + event.delta();
    pos.x = pos.x.clamp(0.0, (total_w - 1.0).max(0.0));
    pos.y = pos.y.clamp(0.0, (total_h - 1.0).max(0.0));
    state.pointer_location = pos;

    let serial = SERIAL_COUNTER.next_serial();
    update_pointer_hover(state, pos, serial);
    let under = state.surface_under(pos);

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.motion(
            state,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time: event.time_msec(),
            },
        );
        pointer.frame(state);
    }
}

fn handle_pointer_motion_abs<I: InputBackend>(
    state: &mut VexelState,
    event: I::PointerMotionAbsoluteEvent,
) {
    let mut total_w = 0;
    let mut total_h = 0;
    for o in &state.outputs {
        if let Some(g) = state.space.output_geometry(o) {
            total_w = total_w.max(g.loc.x + g.size.w);
            total_h = total_h.max(g.loc.y + g.size.h);
        }
    }
    if total_w <= 0 || total_h <= 0 {
        return;
    }

    let pos = event.position_transformed(smithay::utils::Size::from((total_w, total_h)));
    state.pointer_location = pos;

    let serial = SERIAL_COUNTER.next_serial();
    update_pointer_hover(state, pos, serial);
    let under = state.surface_under(pos);

    if let Some(pointer) = state.seat.get_pointer() {
        pointer.motion(
            state,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time: event.time_msec(),
            },
        );
        pointer.frame(state);
    }
}

fn handle_pointer_button<I: InputBackend>(state: &mut VexelState, event: I::PointerButtonEvent) {
    state.super_tap_armed = false;
    state.super_tap_pressed_at = None;
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let serial = SERIAL_COUNTER.next_serial();
    let button = event.button_code();
    let button_state = event.state();

    // Trigger titlebar buttons (Close / Maximize / Minimize) on Release only if still over the same button!
    if button_state == ButtonState::Released && button == BTN_LEFT {
        if let Some((pressed_key, pressed_btn)) = state.pressed_titlebar_btn.take() {
            let pos = pointer.current_location();
            match (pressed_btn, hit_test(state, pos)) {
                (TitlebarBtn::Close, Some(HitResult::CloseButton(window)))
                    if VexelState::window_key(&window) == Some(pressed_key) =>
                {
                    if let Some(toplevel) = window.toplevel() {
                        toplevel.send_close();
                        let _ = state.display_handle.flush_clients();
                    }
                }
                (TitlebarBtn::Maximize, Some(HitResult::MaximizeButton(window)))
                    if VexelState::window_key(&window) == Some(pressed_key) =>
                {
                    state.focus_window(&window, serial);
                    state.snap_window(&window, SnapZone::Maximize);
                }
                (TitlebarBtn::Minimize, Some(HitResult::MinimizeButton(window)))
                    if VexelState::window_key(&window) == Some(pressed_key) =>
                {
                    state.minimize_window(&window);
                }
                _ => {}
            }
            return;
        }
    }

    if button_state == ButtonState::Pressed && !pointer.is_grabbed() {
        let pos = pointer.current_location();

        // Layer-shell Overlay & Top surfaces (e.g. Taskbar, Start Menu, Quick Launcher) take priority!
        if let Some((layer_surface, _)) = state.layer_surface_under(
            pos,
            &[
                smithay::wayland::shell::wlr_layer::Layer::Overlay,
                smithay::wayland::shell::wlr_layer::Layer::Top,
            ],
        ) {
            let wants_kb = state.layer_wants_keyboard(&layer_surface);

            if wants_kb {
                if let Some(kb) = state.seat.get_keyboard() {
                    kb.set_focus(state, Some(layer_surface), serial);
                    state.refresh_toplevel_activation();
                }
            }
            pointer.button(
                state,
                &ButtonEvent {
                    button,
                    state: button_state,
                    serial,
                    time: event.time_msec(),
                },
            );
            pointer.frame(state);
            return;
        }

        match hit_test(state, pos) {
            Some(HitResult::SnapDivider { output_name }) if button == BTN_LEFT => {
                let start_data = PointerGrabStartData {
                    focus: None,
                    button,
                    location: pos,
                };
                state.wm_cursor_override = Some(CursorIcon::EwResize);
                state.snap_divider_hovered = Some(output_name.clone());
                let grab = SnapDividerGrab {
                    start_data,
                    output_name,
                    last_update: Instant::now() - Duration::from_millis(20),
                };
                pointer.set_grab(state, grab, serial, Focus::Clear);
                return;
            }
            Some(HitResult::CloseButton(window)) if button == BTN_LEFT => {
                if let Some(key) = VexelState::window_key(&window) {
                    state.focus_window(&window, serial);
                    state.pressed_titlebar_btn = Some((key, TitlebarBtn::Close));
                }
                return;
            }
            Some(HitResult::MaximizeButton(window)) if button == BTN_LEFT => {
                if let Some(key) = VexelState::window_key(&window) {
                    state.focus_window(&window, serial);
                    state.pressed_titlebar_btn = Some((key, TitlebarBtn::Maximize));
                }
                return;
            }
            Some(HitResult::MinimizeButton(window)) if button == BTN_LEFT => {
                if let Some(key) = VexelState::window_key(&window) {
                    state.focus_window(&window, serial);
                    state.pressed_titlebar_btn = Some((key, TitlebarBtn::Minimize));
                }
                return;
            }
            Some(HitResult::Titlebar(window)) if button == BTN_LEFT => {
                state.focus_window(&window, serial);

                // Check double-click on titlebar -> toggle maximize
                let win_key = VexelState::window_key(&window).unwrap_or(0);
                let now = Instant::now();
                let is_double_click = state
                    .last_titlebar_click
                    .map(|(prev_key, prev_time)| {
                        prev_key == win_key && now.duration_since(prev_time) <= DOUBLE_CLICK_WINDOW
                    })
                    .unwrap_or(false);

                if is_double_click {
                    state.last_titlebar_click = None;
                    state.snap_window(&window, SnapZone::Maximize);
                    return;
                }
                state.last_titlebar_click = Some((win_key, now));

                // Defer unsnap until actual drag (> 6px) so single/double clicks never disturb maximized windows
                let initial_window_location = state.space.element_location(&window).unwrap_or_default();
                let pending_unsnap = state.window_is_snapped(&window);
                let start_data = PointerGrabStartData {
                    focus: None,
                    button,
                    location: pos,
                };
                let grab = MoveSurfaceGrab {
                    start_data,
                    window,
                    initial_window_location,
                    drag_started: false,
                    pending_unsnap,
                };
                state.wm_cursor_override = Some(CursorIcon::Grabbing);
                pointer.set_grab(state, grab, serial, Focus::Clear);
                return;
            }
            Some(HitResult::Resize { window, edges }) if button == BTN_LEFT => {
                state.focus_window(&window, serial);
                state.clear_window_snap(&window);
                if let Some(loc) = state.space.element_location(&window) {
                    let size = window.geometry().size;
                    let start_data = PointerGrabStartData {
                        focus: None,
                        button,
                        location: pos,
                    };
                    let grab = ResizeSurfaceGrab {
                        start_data,
                        window,
                        edges,
                        initial_rect: Rectangle::new(loc, size),
                        last_sent_size: size,
                        pending_size: size,
                        last_configure: Instant::now() - Duration::from_millis(16),
                    };
                    state.wm_cursor_override = Some(cursor_icon_for_resize_edges(edges));
                    pointer.set_grab(state, grab, serial, Focus::Clear);
                    return;
                }
            }
            Some(HitResult::Client(window)) => {
                state.focus_window(&window, serial);

                // Power-user bonus: Super/Alt+Left-Click anywhere moves the window
                if button == BTN_LEFT && (state.modifiers_logo || state.modifiers_alt) {
                    let initial_window_location = state.space.element_location(&window).unwrap_or_default();
                    let pending_unsnap = state.window_is_snapped(&window);
                    let start_data = PointerGrabStartData {
                        focus: None,
                        button,
                        location: pos,
                    };
                    let grab = MoveSurfaceGrab {
                        start_data,
                        window,
                        initial_window_location,
                        drag_started: false,
                        pending_unsnap,
                    };
                    state.wm_cursor_override = Some(CursorIcon::Grabbing);
                    pointer.set_grab(state, grab, serial, Focus::Clear);
                    return;
                }
            }
            Some(_) => {}
            None => {
                if let Some(kb) = state.seat.get_keyboard() {
                    kb.set_focus(state, None, serial);
                    state.refresh_toplevel_activation();
                }
                if button == BTN_RIGHT {
                    state.notify_shell(&format!(
                        "desktop_menu {} {}",
                        pos.x.round() as i32,
                        pos.y.round() as i32
                    ));
                } else if button == BTN_LEFT {
                    state.notify_shell("close_popups");
                }
            }
        }
    }

    pointer.button(
        state,
        &ButtonEvent {
            button,
            state: button_state,
            serial,
            time: event.time_msec(),
        },
    );
    pointer.frame(state);
}

fn handle_pointer_axis<I: InputBackend>(state: &mut VexelState, event: I::PointerAxisEvent) {
    state.super_tap_armed = false;
    state.super_tap_pressed_at = None;
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let source = event.source();
    let horiz = event
        .amount(Axis::Horizontal)
        .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0);
    let vert = event
        .amount(Axis::Vertical)
        .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0);

    let mut frame = AxisFrame::new(event.time_msec()).source(source);
    if horiz != 0.0 {
        frame = frame.value(Axis::Horizontal, horiz);
    }
    if vert != 0.0 {
        frame = frame.value(Axis::Vertical, vert);
    }
    if source == AxisSource::Finger {
        if event.amount(Axis::Horizontal) == Some(0.0) {
            frame = frame.stop(Axis::Horizontal);
        }
        if event.amount(Axis::Vertical) == Some(0.0) {
            frame = frame.stop(Axis::Vertical);
        }
    }

    pointer.axis(state, frame);
    pointer.frame(state);
}
