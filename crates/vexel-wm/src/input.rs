use std::time::{Duration, Instant};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
        GestureEndEvent, GesturePinchUpdateEvent as InputPinchUpdateEvent,
        GestureSwipeUpdateEvent as InputSwipeUpdateEvent, InputBackend, InputEvent, KeyState,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, Switch,
        SwitchState, SwitchToggleEvent,
    },
    input::{
        keyboard::{keysyms, FilterResult, Keycode, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
            GrabStartData as PointerGrabStartData, MotionEvent, RelativeMotionEvent,
        },
    },
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::pointer_constraints::{with_pointer_constraint, PointerConstraint},
};
use tracing::{info, warn};
use vexel_protocol::{BindAction, Keybind, Modifiers, SnapZone};

use crate::cursors::cursor_icon_for_resize_edges;
use crate::decorations::{hit_test, HitResult};
use crate::grabs::{MoveSurfaceGrab, ResizeSurfaceGrab, SnapDividerGrab};
use crate::state::{TitlebarBtn, VexelState};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(350);

pub fn process_input_event<I: InputBackend>(state: &mut VexelState, event: InputEvent<I>) {
    state.touch_activity();
    match event {
        InputEvent::Keyboard { event, .. } => {
            state.mark_dirty();
            handle_keyboard::<I>(state, event);
        }
        InputEvent::PointerMotion { event, .. } => handle_pointer_motion::<I>(state, event),
        InputEvent::PointerMotionAbsolute { event, .. } => {
            handle_pointer_motion_abs::<I>(state, event)
        }
        InputEvent::PointerButton { event, .. } => {
            state.mark_dirty();
            handle_pointer_button::<I>(state, event);
        }
        InputEvent::PointerAxis { event, .. } => {
            state.mark_dirty();
            handle_pointer_axis::<I>(state, event);
        }
        InputEvent::GestureSwipeBegin { event, .. } => {
            let fingers = event.fingers();
            if fingers == 3 && !state.is_screen_locked() && !state.is_greeter_mode() {
                state.swipe_gesture = Some((fingers, 0.0, 0.0));
            } else if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_swipe_begin(
                    state,
                    &GestureSwipeBeginEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                        fingers,
                    },
                );
            }
        }
        InputEvent::GestureSwipeUpdate { event, .. } => {
            if let Some((_, ref mut dx, ref mut dy)) = state.swipe_gesture {
                let d = event.delta();
                *dx += d.x;
                *dy += d.y;
            } else if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_swipe_update(
                    state,
                    &GestureSwipeUpdateEvent {
                        time: event.time_msec(),
                        delta: event.delta(),
                    },
                );
            }
        }
        InputEvent::GestureSwipeEnd { event, .. } => {
            if let Some((fingers, dx, dy)) = state.swipe_gesture.take() {
                if !event.cancelled()
                    && !state.is_screen_locked()
                    && !state.is_greeter_mode()
                    && fingers == 3
                {
                    if dx.abs() >= 60.0 && dx.abs() > dy.abs() * 1.4 {
                        // 3-finger horizontal swipe switches virtual desktops
                        state.switch_desktop_delta(if dx > 0.0 { -1 } else { 1 });
                    } else if dy <= -60.0 && dy.abs() > dx.abs() * 1.4 {
                        // 3-finger swipe up toggles Quick Launcher
                        state.notify_shell("toggle_launcher");
                    }
                }
            } else if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_swipe_end(
                    state,
                    &GestureSwipeEndEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
        }
        InputEvent::GesturePinchBegin { event, .. } => {
            if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_pinch_begin(
                    state,
                    &GesturePinchBeginEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
        }
        InputEvent::GesturePinchUpdate { event, .. } => {
            if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_pinch_update(
                    state,
                    &GesturePinchUpdateEvent {
                        time: event.time_msec(),
                        delta: event.delta(),
                        scale: event.scale(),
                        rotation: event.rotation(),
                    },
                );
            }
        }
        InputEvent::GesturePinchEnd { event, .. } => {
            if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_pinch_end(
                    state,
                    &GesturePinchEndEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
        }
        InputEvent::GestureHoldBegin { event, .. } => {
            if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_hold_begin(
                    state,
                    &GestureHoldBeginEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
        }
        InputEvent::GestureHoldEnd { event, .. } => {
            if let Some(pointer) = state.seat.get_pointer() {
                pointer.gesture_hold_end(
                    state,
                    &GestureHoldEndEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
        }
        InputEvent::SwitchToggle { event, .. } if event.switch() == Some(Switch::Lid) => {
            state.handle_lid_switch(event.state() == SwitchState::On);
        }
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
        "backspace" => Some(keysyms::KEY_BackSpace),
        "delete" | "del" => Some(keysyms::KEY_Delete),
        "insert" | "ins" => Some(keysyms::KEY_Insert),
        "home" => Some(keysyms::KEY_Home),
        "end" => Some(keysyms::KEY_End),
        "page_up" | "pageup" | "prior" => Some(keysyms::KEY_Page_Up),
        "page_down" | "pagedown" | "next" => Some(keysyms::KEY_Page_Down),
        "print" | "sys_req" => Some(keysyms::KEY_Print),
        "pause" => Some(keysyms::KEY_Pause),
        "minus" | "-" => Some(keysyms::KEY_minus),
        "equal" | "=" => Some(keysyms::KEY_equal),
        "plus" | "+" => Some(keysyms::KEY_plus),
        "slash" | "/" => Some(keysyms::KEY_slash),
        "backslash" | "\\" => Some(keysyms::KEY_backslash),
        "comma" | "," => Some(keysyms::KEY_comma),
        "period" | "." => Some(keysyms::KEY_period),
        "semicolon" | ";" => Some(keysyms::KEY_semicolon),
        "apostrophe" | "'" => Some(keysyms::KEY_apostrophe),
        "grave" | "`" => Some(keysyms::KEY_grave),
        "bracketleft" | "[" => Some(keysyms::KEY_bracketleft),
        "bracketright" | "]" => Some(keysyms::KEY_bracketright),
        "xf86audioraisevolume" => Some(keysyms::KEY_XF86AudioRaiseVolume),
        "xf86audiolowervolume" => Some(keysyms::KEY_XF86AudioLowerVolume),
        "xf86audiomute" => Some(keysyms::KEY_XF86AudioMute),
        "xf86audiomicmute" => Some(keysyms::KEY_XF86AudioMicMute),
        "xf86audioplay" => Some(keysyms::KEY_XF86AudioPlay),
        "xf86audiopause" => Some(keysyms::KEY_XF86AudioPause),
        "xf86audionext" => Some(keysyms::KEY_XF86AudioNext),
        "xf86audioprev" => Some(keysyms::KEY_XF86AudioPrev),
        "xf86monbrightnessup" => Some(keysyms::KEY_XF86MonBrightnessUp),
        "xf86monbrightnessdown" => Some(keysyms::KEY_XF86MonBrightnessDown),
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

/// The shortcut on the pressed key. `sym` is what the key types with the modifiers held,
/// `base_sym` what it types without them: `Super+Shift+1` is meant although Shift turns the 1
/// into a symbol. A shortcut on the symbol itself goes first.
fn find_keybind<'a>(
    binds: &'a [Keybind],
    modifiers: &ModifiersState,
    sym: u32,
    base_sym: Option<u32>,
) -> Option<&'a Keybind> {
    let find = |sym| {
        binds
            .iter()
            .find(|b| mods_match(b.mods, modifiers) && sym_matches(&b.key, sym))
    };
    find(sym).or_else(|| {
        // Only for Shift, which is part of the shortcut. AltGr is not: AltGr+Q is no Q.
        let shift_only =
            modifiers.shift && !modifiers.iso_level3_shift && !modifiers.iso_level5_shift;
        base_sym.filter(|_| shift_only).and_then(find)
    })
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
        if state.media_key_repeat.as_ref().map(|(k, _)| *k) == Some(keycode) {
            stop_media_key_repeat(state);
        }
    }

    let mut matched_action: Option<BindAction> = None;
    let mut alt_tab_step: Option<(bool, bool)> = None; // (reverse, hold_logo)
    let mut alt_tab_commit = false;
    let mut alt_tab_cancel = false;
    let mut super_tap_fire = false;
    let mut osd_cmd: Option<&'static str> = None;
    let recording = state.is_recording_shortcut();

    keyboard.input::<(), _>(
        state,
        keycode,
        key_state,
        serial,
        time,
        |state, modifiers, handle| {
            state.modifiers_logo = modifiers.logo;
            state.modifiers_alt = modifiers.alt;

            let raw_sym = handle.modified_sym().raw();
            if key_state == KeyState::Pressed
                && raw_sym == keysyms::KEY_Terminate_Server
                && !state.is_screen_locked()
            {
                info!("Terminate_Server (Ctrl+Alt+Backspace) pressed — exiting compositor");
                state.request_exit();
                return FilterResult::Intercept(());
            }
            if key_state == KeyState::Pressed
                && (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&raw_sym)
            {
                let vt = (raw_sym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32;
                info!(vt, "queued VT switch via Ctrl+Alt+F{}", vt);
                state.pending_vt_switch = Some(vt);
                return FilterResult::Intercept(());
            }

            if !state.is_screen_locked() && !state.is_greeter_mode() {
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
                    if state.super_tap_armed && quick_tap && state.alt_tab.is_none() && !recording {
                        super_tap_fire = true;
                    }
                    state.super_tap_armed = false;
                    state.super_tap_pressed_at = None;
                }

                // Commit Alt+Tab / Super+Tab as soon as the held modifier key is released!
                // Forward the modifier release so focused apps never get a stuck Alt/Super key.
                if key_state == KeyState::Released {
                    if let Some(ref at) = state.alt_tab {
                        let mod_released = if at.hold_logo {
                            !modifiers.logo
                        } else {
                            !modifiers.alt
                        };
                        if mod_released {
                            alt_tab_commit = true;
                            return FilterResult::Forward;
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
                        keysyms::KEY_XF86AudioMicMute => {
                            osd_cmd = Some("osd mic_mute");
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioPlay | keysyms::KEY_XF86AudioPause => {
                            osd_cmd = Some("osd media_play_pause");
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioNext => {
                            osd_cmd = Some("osd media_next");
                            return FilterResult::Intercept(());
                        }
                        keysyms::KEY_XF86AudioPrev => {
                            osd_cmd = Some("osd media_prev");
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

                    // While Alt+Tab overlay is open, swallow all non-modifier keys so nothing leaks
                    // to the focused app or global shortcuts underneath!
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
                            keysyms::KEY_Delete | keysyms::KEY_q => {
                                if let Some(entry) = at.entries.get(at.selected) {
                                    let id = entry.id;
                                    if let Some(win) = state.find_window_by_id(id) {
                                        if let Some(toplevel) = win.toplevel() {
                                            toplevel.send_close();
                                        }
                                    }
                                }
                                alt_tab_cancel = true;
                                return FilterResult::Intercept(());
                            }
                            keysyms::KEY_Alt_L
                            | keysyms::KEY_Alt_R
                            | keysyms::KEY_Super_L
                            | keysyms::KEY_Super_R
                            | keysyms::KEY_Shift_L
                            | keysyms::KEY_Shift_R
                            | keysyms::KEY_Control_L
                            | keysyms::KEY_Control_R => {}
                            _ => {
                                return FilterResult::Intercept(());
                            }
                        }
                    }

                    // Settings is recording a combination: it wants the ones in use as well.
                    if recording {
                        return FilterResult::Forward;
                    }

                    let base_sym = handle.raw_syms().first().map(|s| s.raw());
                    if let Some(bind) =
                        find_keybind(&state.config.keybinds, modifiers, sym, base_sym)
                    {
                        matched_action = Some(bind.action.clone());
                        return FilterResult::Intercept(());
                    }
                }
            }
            FilterResult::Forward
        },
    );

    if let Some(cmd) = osd_cmd {
        press_media_key(state, keycode, cmd);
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

fn stop_media_key_repeat(state: &mut VexelState) {
    if let Some((_, token)) = state.media_key_repeat.take() {
        state.loop_handle.remove(token);
    }
}

/// A media key was pressed. Holding it down goes on changing volume and brightness: clients
/// repeat keys themselves, but these never get to one. The others only act once.
fn press_media_key(state: &mut VexelState, keycode: Keycode, cmd: &'static str) {
    state.notify_shell(cmd);
    stop_media_key_repeat(state);
    if !matches!(
        cmd,
        "osd vol_up" | "osd vol_down" | "osd bright_up" | "osd bright_down"
    ) {
        return;
    }
    let keyboard = &state.config.input.keyboard;
    let delay = Duration::from_millis(keyboard.repeat_delay.clamp(100, 1000) as u64);
    // Each step is 5 %: faster than this it cannot be stopped where it should.
    let interval = Duration::from_millis(1000 / keyboard.repeat_rate.clamp(5, 20) as u64);
    let timer = Timer::from_duration(delay);
    match state.loop_handle.insert_source(timer, move |_, _, state| {
        if !state.pressed_keys.contains(&keycode) || state.is_screen_locked() {
            state.media_key_repeat = None;
            return TimeoutAction::Drop;
        }
        state.notify_shell(cmd);
        TimeoutAction::ToDuration(interval)
    }) {
        Ok(token) => state.media_key_repeat = Some((keycode, token)),
        Err(err) => warn!(error = %err, "failed to repeat a held media key"),
    }
}

/// Releases all held keys (especially Alt/Super modifiers!) when the nested winit host window
/// loses focus, preventing stuck modifiers that hijack Enter or block terminal typing.
pub fn release_all_pressed_keys(state: &mut VexelState) {
    state.cancel_alt_tab();
    state.pressed_titlebar_btn = None;
    state.hovered_titlebar_btn = None;
    stop_media_key_repeat(state);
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
        keyboard.input::<(), _>(
            state,
            keycode,
            KeyState::Released,
            serial,
            time,
            |state, modifiers, _| {
                state.modifiers_logo = modifiers.logo;
                state.modifiers_alt = modifiers.alt;
                FilterResult::Forward
            },
        );
    }
    state.modifiers_logo = false;
    state.modifiers_alt = false;
}

fn execute_bind_action(state: &mut VexelState, action: BindAction) {
    match action {
        BindAction::Spawn(cmd) => state.spawn_user_command(&cmd),
        BindAction::Snap(zone) => {
            if let Some(win) = state.focused_window() {
                state.smart_keyboard_snap(&win, zone);
            }
        }
        BindAction::ToggleMaximize => {
            if let Some(win) = state.focused_window() {
                state.smart_keyboard_snap(&win, SnapZone::Maximize);
            }
        }
        BindAction::UnmaximizeOrMinimize => {
            if let Some(win) = state.focused_window() {
                state.unmaximize_or_minimize_window(&win);
            }
        }
        BindAction::MinimizeFocused => {
            if let Some(win) = state.focused_window() {
                state.minimize_window(&win);
            }
        }
        BindAction::ToggleLauncher => state.notify_shell("toggle_launcher"),
        BindAction::ToggleStartMenu => state.notify_shell("toggle_start"),
        BindAction::ToggleEmoji => state.notify_shell("toggle_emoji"),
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
                state.remember_output_layout();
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
        BindAction::MoveWindowToDesktopDelta(delta) => {
            if let Some(win) = state.focused_window() {
                state.move_window_to_desktop_delta(&win, delta);
            }
        }
        BindAction::MoveWindowToMonitor(delta) => {
            if let Some(win) = state.focused_window() {
                state.move_window_to_monitor(&win, delta);
            }
        }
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

fn update_pointer_hover(
    state: &mut VexelState,
    pos: Point<f64, Logical>,
    serial: smithay::utils::Serial,
) {
    if state.is_screen_locked() {
        state.wm_cursor_override = None;
        state.snap_divider_hovered = None;
        state.hovered_titlebar_btn = None;
        return;
    }
    if state
        .seat
        .get_pointer()
        .map(|p| p.is_grabbed())
        .unwrap_or(false)
    {
        return;
    }

    if state.alt_tab.is_some() {
        state.hovered_titlebar_btn = None;
        state.snap_divider_hovered = None;
        if let Some(Some(idx)) = crate::decorations::alt_tab_hit_test(state, pos) {
            state.wm_cursor_override = Some(CursorIcon::Pointer);
            if let Some(ref mut at) = state.alt_tab {
                if at.selected != idx && idx < at.entries.len() {
                    at.selected = idx;
                    state.mark_dirty();
                }
            }
        } else {
            state.wm_cursor_override = Some(CursorIcon::Default);
        }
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
        state.hovered_titlebar_btn = None;
        return;
    }

    let allow_ffm = state.config.focus_follows_mouse
        && !state.layer_has_exclusive_keyboard()
        && state.alt_tab.is_none();

    match hit_test(state, pos) {
        Some(HitResult::SnapDivider { output_name }) => {
            state.wm_cursor_override = Some(CursorIcon::EwResize);
            state.snap_divider_hovered = Some(output_name);
            state.hovered_titlebar_btn = None;
        }
        Some(HitResult::Resize { edges, .. }) => {
            state.wm_cursor_override = Some(cursor_icon_for_resize_edges(edges));
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn = None;
        }
        Some(HitResult::CloseButton(win)) => {
            state.wm_cursor_override = Some(CursorIcon::Pointer);
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn =
                VexelState::window_key(&win).map(|k| (k, TitlebarBtn::Close));
        }
        Some(HitResult::MaximizeButton(win)) => {
            state.wm_cursor_override = Some(CursorIcon::Pointer);
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn =
                VexelState::window_key(&win).map(|k| (k, TitlebarBtn::Maximize));
        }
        Some(HitResult::MinimizeButton(win)) => {
            state.wm_cursor_override = Some(CursorIcon::Pointer);
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn =
                VexelState::window_key(&win).map(|k| (k, TitlebarBtn::Minimize));
        }
        Some(HitResult::Titlebar(window)) => {
            state.wm_cursor_override = Some(CursorIcon::Default);
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn = None;
            if allow_ffm && state.focused_window().as_ref() != Some(&window) {
                state.focus_window_no_raise(&window, serial);
            }
        }
        Some(HitResult::Client(window)) => {
            state.wm_cursor_override = None;
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn = None;
            if allow_ffm && state.focused_window().as_ref() != Some(&window) {
                state.focus_window_no_raise(&window, serial);
            }
        }
        None => {
            state.wm_cursor_override = None;
            state.snap_divider_hovered = None;
            state.hovered_titlebar_btn = None;
        }
    }
}

fn handle_pointer_motion<I: InputBackend>(state: &mut VexelState, event: I::PointerMotionEvent) {
    if state.outputs.is_empty() {
        return;
    }

    let delta = event.delta();
    let delta_unaccel = event.delta_unaccel();
    let serial = SERIAL_COUNTER.next_serial();

    // Respect active zwp-pointer-constraints-v1 (FPS games, Blender, VM viewers)
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let focused_under = state.surface_under(state.pointer_location);
    let mut locked = false;
    let mut confined_bounds: Option<Rectangle<f64, Logical>> = None;

    if let Some((ref surf, surf_loc)) = focused_under {
        if pointer.current_focus().as_ref() == Some(surf) {
            with_pointer_constraint(surf, &pointer, |constraint| {
                if let Some(c) = constraint {
                    if !c.is_active() {
                        c.activate();
                    }
                    match &*c {
                        PointerConstraint::Locked(_) => {
                            locked = true;
                        }
                        PointerConstraint::Confined(conf) => {
                            if let Some(region) = conf.region() {
                                if let Some((_, first_rect)) = region.rects.first() {
                                    confined_bounds = Some(Rectangle::new(
                                        (
                                            surf_loc.x + first_rect.loc.x as f64,
                                            surf_loc.y + first_rect.loc.y as f64,
                                        )
                                            .into(),
                                        (first_rect.size.w as f64, first_rect.size.h as f64).into(),
                                    ));
                                }
                            } else if let Some(win) = state.space.elements().find(|w| {
                                w.toplevel()
                                    .map(|t| t.wl_surface() == surf)
                                    .unwrap_or(false)
                            }) {
                                let wgeo = win.geometry();
                                confined_bounds = Some(Rectangle::new(
                                    surf_loc,
                                    (wgeo.size.w as f64, wgeo.size.h as f64).into(),
                                ));
                            }
                        }
                    }
                }
            });
        }
    }

    if locked {
        pointer.relative_motion(
            state,
            focused_under,
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                utime: event.time(),
            },
        );
        pointer.frame(state);
        return;
    }

    let prev_out = state.output_at(state.pointer_location).map(|o| o.name());
    let mut raw_pos = state.pointer_location + delta;
    if let Some(bounds) = confined_bounds {
        raw_pos.x = raw_pos.x.clamp(
            bounds.loc.x,
            (bounds.loc.x + bounds.size.w - 1.0).max(bounds.loc.x),
        );
        raw_pos.y = raw_pos.y.clamp(
            bounds.loc.y,
            (bounds.loc.y + bounds.size.h - 1.0).max(bounds.loc.y),
        );
    }
    let pos = state.clamp_pointer_to_outputs(state.pointer_location, raw_pos);
    state.mark_dnd_icon_dirty();
    state.pointer_location = pos;
    state.mark_dnd_icon_dirty();
    let cur_out = state.output_at(pos).map(|o| o.name());

    if let Some(ref name) = cur_out {
        state.mark_output_dirty(name);
    }
    if prev_out != cur_out {
        if let Some(ref name) = prev_out {
            state.mark_output_dirty(name);
        }
    }

    update_pointer_hover(state, pos, serial);
    state.position_dragged_toplevel(pos);
    let under = state.surface_under(pos);

    pointer.motion(
        state,
        under.clone(),
        &MotionEvent {
            location: pos,
            serial,
            time: event.time_msec(),
        },
    );
    pointer.relative_motion(
        state,
        under.clone(),
        &RelativeMotionEvent {
            delta,
            delta_unaccel,
            utime: event.time(),
        },
    );
    pointer.frame(state);

    // Activate any pending pointer constraint when entering a constrained surface
    if let Some((ref surf, _)) = under {
        with_pointer_constraint(surf, &pointer, |constraint| {
            if let Some(c) = constraint {
                if !c.is_active() {
                    c.activate();
                }
            }
        });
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

    let prev_out = state.output_at(state.pointer_location).map(|o| o.name());
    let raw_pos = event.position_transformed(smithay::utils::Size::from((total_w, total_h)));
    let pos = state.clamp_pointer_to_outputs(state.pointer_location, raw_pos);
    state.mark_dnd_icon_dirty();
    state.pointer_location = pos;
    state.mark_dnd_icon_dirty();
    let cur_out = state.output_at(pos).map(|o| o.name());

    if let Some(ref name) = cur_out {
        state.mark_output_dirty(name);
    }
    if prev_out != cur_out {
        if let Some(ref name) = prev_out {
            state.mark_output_dirty(name);
        }
    }

    let serial = SERIAL_COUNTER.next_serial();
    update_pointer_hover(state, pos, serial);
    state.position_dragged_toplevel(pos);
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

    if event.state() == ButtonState::Pressed {
        state.follow_resting_pointer();
    }
    let serial = SERIAL_COUNTER.next_serial();
    let button = event.button_code();
    let button_state = event.state();

    // While the screen is locked, NEVER hit-test or dispatch actions to hidden desktop windows/layers.
    if state.is_screen_locked() {
        state.pressed_titlebar_btn = None;
        if button_state == ButtonState::Pressed {
            let pos = pointer.current_location();
            if let Some((surf, _)) = state.surface_under(pos) {
                if let Some(kb) = state.seat.get_keyboard() {
                    kb.set_focus(state, Some(surf), serial);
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
        return;
    }

    // Trigger titlebar buttons (Close / Maximize / Minimize) on Release only if still over the same button!
    if button_state == ButtonState::Released && button == BTN_LEFT {
        if state.active_toplevel_drag.is_some() {
            state.finish_toplevel_drag();
        }
        if let Some((pressed_key, pressed_btn)) = state.pressed_titlebar_btn.take() {
            let pos = pointer.current_location();
            match (pressed_btn, hit_test(state, pos)) {
                (TitlebarBtn::Close, Some(HitResult::CloseButton(window)))
                    if VexelState::window_key(&window).as_ref() == Some(&pressed_key) =>
                {
                    if let Some(toplevel) = window.toplevel() {
                        toplevel.send_close();
                        let _ = state.display_handle.flush_clients();
                    }
                }
                (TitlebarBtn::Maximize, Some(HitResult::MaximizeButton(window)))
                    if VexelState::window_key(&window).as_ref() == Some(&pressed_key) =>
                {
                    state.focus_window(&window, serial);
                    state.snap_window(&window, SnapZone::Maximize);
                }
                (TitlebarBtn::Minimize, Some(HitResult::MinimizeButton(window)))
                    if VexelState::window_key(&window).as_ref() == Some(&pressed_key) =>
                {
                    state.minimize_window(&window);
                }
                _ => {}
            }
            return;
        }
    }

    if button_state == ButtonState::Pressed && state.alt_tab.is_some() {
        let pos = pointer.current_location();
        match crate::decorations::alt_tab_hit_test(state, pos) {
            Some(Some(idx)) if button == BTN_LEFT => {
                if let Some(ref mut at) = state.alt_tab {
                    if idx < at.entries.len() {
                        at.selected = idx;
                    }
                }
                state.commit_alt_tab(serial);
            }
            Some(None) => {}
            _ => {
                state.cancel_alt_tab();
            }
        }
        return;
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

                // Check double-click on titlebar (time AND <= 6px pointer distance) -> toggle maximize
                let win_key = VexelState::window_key(&window);
                let now = Instant::now();
                let is_double_click = win_key
                    .as_ref()
                    .zip(state.last_titlebar_click.as_ref())
                    .map(|(wk, (prev_key, prev_time, prev_pos))| {
                        prev_key == wk
                            && now.duration_since(*prev_time) <= DOUBLE_CLICK_WINDOW
                            && (pos.x - prev_pos.x).hypot(pos.y - prev_pos.y) <= 6.0
                    })
                    .unwrap_or(false);

                if is_double_click {
                    state.last_titlebar_click = None;
                    state.snap_window(&window, SnapZone::Maximize);
                    return;
                }
                state.last_titlebar_click = win_key.map(|k| (k, now, pos));

                // Defer unsnap & Grabbing cursor until actual drag (> 6px)
                let initial_window_location =
                    state.space.element_location(&window).unwrap_or_default();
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
                    from_titlebar: true,
                };
                pointer.set_grab(state, grab, serial, Focus::Clear);
                return;
            }
            Some(HitResult::Titlebar(window)) if button == BTN_RIGHT => {
                state.focus_window(&window, serial);
                if let Some(wid) = VexelState::window_key(&window)
                    .and_then(|k| state.window_meta.get(&k))
                    .map(|m| m.id)
                {
                    let anchor = state.shell_menu_anchor(pos);
                    state.notify_shell(&format!("window_menu {wid} {anchor}"));
                }
                return;
            }
            Some(HitResult::Titlebar(window)) if button == 0x112 => {
                // Middle-click on titlebar lowers the window behind other windows
                state.lower_window(&window);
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
                        button,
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
                    let initial_window_location =
                        state.space.element_location(&window).unwrap_or_default();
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
                        from_titlebar: false,
                    };
                    pointer.set_grab(state, grab, serial, Focus::Clear);
                    return;
                }

                // Power-user bonus: Super/Alt+Right-Drag resizes from nearest corner/edges
                if button == BTN_RIGHT
                    && (state.modifiers_logo || state.modifiers_alt)
                    && !state.window_is_fullscreen(&window)
                {
                    state.clear_window_snap(&window);
                    if let Some(loc) = state.space.element_location(&window) {
                        let size = window.geometry().size;
                        let cx = loc.x as f64 + size.w as f64 * 0.5;
                        let cy = loc.y as f64 + size.h as f64 * 0.5;
                        let edges = crate::decorations::ResizeEdges {
                            left: pos.x < cx,
                            right: pos.x >= cx,
                            top: pos.y < cy,
                            bottom: pos.y >= cy,
                        };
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
                            button,
                        };
                        state.wm_cursor_override = Some(cursor_icon_for_resize_edges(edges));
                        pointer.set_grab(state, grab, serial, Focus::Clear);
                        return;
                    }
                }
            }
            // Never forward clicks on WM chrome (titlebar buttons, borders, divider) to background windows!
            Some(_) => {
                return;
            }
            None => {
                if let Some(kb) = state.seat.get_keyboard() {
                    kb.set_focus(state, None, serial);
                    state.refresh_toplevel_activation();
                }
                if button == BTN_RIGHT {
                    let anchor = state.shell_menu_anchor(pos);
                    state.notify_shell(&format!("desktop_menu {anchor}"));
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
    state.follow_resting_pointer();
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let source = event.source();
    let horiz_v120 = event.amount_v120(Axis::Horizontal);
    let vert_v120 = event.amount_v120(Axis::Vertical);
    let horiz = event
        .amount(Axis::Horizontal)
        .filter(|&v| v != 0.0)
        .or_else(|| horiz_v120.map(|v| v * 15.0 / 120.0))
        .unwrap_or(0.0);
    let vert = event
        .amount(Axis::Vertical)
        .filter(|&v| v != 0.0)
        .or_else(|| vert_v120.map(|v| v * 15.0 / 120.0))
        .unwrap_or(0.0);

    let mut frame = AxisFrame::new(event.time_msec()).source(source);
    if horiz != 0.0 || horiz_v120.is_some_and(|v| v != 0.0) {
        frame = frame
            .relative_direction(Axis::Horizontal, event.relative_direction(Axis::Horizontal))
            .value(Axis::Horizontal, horiz);
        if let Some(v120) = horiz_v120 {
            frame = frame.v120(Axis::Horizontal, v120.round() as i32);
        } else if source == AxisSource::Wheel {
            frame = frame.v120(Axis::Horizontal, (horiz / 15.0 * 120.0).round() as i32);
        }
    }
    if vert != 0.0 || vert_v120.is_some_and(|v| v != 0.0) {
        frame = frame
            .relative_direction(Axis::Vertical, event.relative_direction(Axis::Vertical))
            .value(Axis::Vertical, vert);
        if let Some(v120) = vert_v120 {
            frame = frame.v120(Axis::Vertical, v120.round() as i32);
        } else if source == AxisSource::Wheel {
            frame = frame.v120(Axis::Vertical, (vert / 15.0 * 120.0).round() as i32);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::make_test_state;
    use vexel_protocol::VexelConfig;

    #[test]
    fn holding_a_volume_or_brightness_key_goes_on_changing_it() {
        let (mut event_loop, _display, mut state) = make_test_state();
        let (tx, sent) = std::sync::mpsc::sync_channel(64);
        state.shell_notify_tx = tx;
        state.config.input.keyboard.repeat_delay = 100;
        state.config.input.keyboard.repeat_rate = 20;
        let (louder, mute) = (Keycode::new(123), Keycode::new(121));
        // How many times `cmd` was sent within `ms`.
        let mut count = |state: &mut VexelState, cmd: &str, ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                event_loop
                    .dispatch(Some(Duration::from_millis(5)), state)
                    .unwrap();
            }
            let all: Vec<String> = sent.try_iter().collect();
            assert!(all.iter().all(|c| c == cmd), "{all:?}");
            all.len()
        };

        state.pressed_keys.push(louder);
        press_media_key(&mut state, louder, "osd vol_up");
        assert_eq!(count(&mut state, "osd vol_up", 50), 1, "a short press");
        let held = count(&mut state, "osd vol_up", 400);
        assert!((2..=8).contains(&held), "{held} repeats");

        // Let go (also when the session loses the keyboard): nothing more comes.
        release_all_pressed_keys(&mut state);
        assert!(state.media_key_repeat.is_none());
        assert_eq!(count(&mut state, "osd vol_up", 200), 0);

        // Mute does not flicker.
        state.pressed_keys.push(mute);
        press_media_key(&mut state, mute, "osd vol_mute");
        assert_eq!(count(&mut state, "osd vol_mute", 300), 1);
    }

    #[test]
    fn shortcuts_with_shift_and_a_digit_work_on_every_layout() {
        const SHIFT: u32 = 50;
        const ALTGR: u32 = 108;
        const SUPER: u32 = 133;
        const CTRL: u32 = 37;
        // The keys 1, 2, 7 and Q.
        let (one, two, seven, q) = (10, 11, 16, 24);

        let (_event_loop, _display, mut state) = make_test_state();
        // What the shortcuts in `keys` do when `held` and then `key` are pressed.
        let mut press = |layout: &str, keys: &[&str], held: &[u32], key: u32| {
            state.config.input.keyboard.layout = layout.into();
            state.config.input.keyboard.variant = String::new();
            state.apply_input_config();
            let kdl: String = keys
                .iter()
                .map(|combo| format!("bind \"{combo}\" {{ close-focused; }}\n"))
                .collect();
            let config = VexelConfig::from_kdl_str(&format!("keybinds {{\n{kdl}}}")).unwrap();
            let binds: Vec<Keybind> = keys
                .iter()
                .filter_map(|combo| config.keybinds.iter().find(|b| b.combo_string() == *combo))
                .cloned()
                .collect();
            assert_eq!(binds.len(), keys.len());
            let kb = state.seat.get_keyboard().unwrap();
            let mut send = |code: u32, key_state| {
                kb.input(
                    &mut state,
                    Keycode::new(code),
                    key_state,
                    SERIAL_COUNTER.next_serial(),
                    0,
                    |_, mods, handle| {
                        let base = handle.raw_syms().first().map(|s| s.raw());
                        let sym = handle.modified_sym().raw();
                        FilterResult::Intercept(
                            find_keybind(&binds, mods, sym, base).map(Keybind::combo_string),
                        )
                    },
                )
                .flatten()
            };
            for code in held {
                send(*code, KeyState::Pressed);
            }
            let hit = send(key, KeyState::Pressed);
            for code in held.iter().chain([&key]) {
                send(*code, KeyState::Released);
            }
            hit
        };

        let desktops = ["Super+Ctrl+1", "Super+Ctrl+Shift+1", "Super+Ctrl+Shift+2"];
        for layout in ["us", "de"] {
            let held = [SUPER, CTRL, SHIFT];
            let hit = press(layout, &desktops, &held, one);
            assert_eq!(hit.as_deref(), Some("Super+Ctrl+Shift+1"), "{layout}");
            let hit = press(layout, &desktops, &held, two);
            assert_eq!(hit.as_deref(), Some("Super+Ctrl+Shift+2"), "{layout}");
            let hit = press(layout, &desktops, &held[..2], one);
            assert_eq!(hit.as_deref(), Some("Super+Ctrl+1"), "{layout}");
            assert_eq!(press(layout, &desktops, &held, seven), None, "{layout}");
        }

        // On a German keyboard Shift+7 is the slash: its shortcut goes first, wherever it is.
        let both = ["Super+Shift+7", "Super+Shift+slash"];
        let hit = press("de", &both, &[SUPER, SHIFT], seven);
        assert_eq!(hit.as_deref(), Some("Super+Shift+slash"));
        let hit = press("us", &both, &[SUPER, SHIFT], seven);
        assert_eq!(hit.as_deref(), Some("Super+Shift+7"));

        // AltGr+Q types an @ and must not close the window.
        let close = ["Super+q", "Super+Shift+q"];
        assert_eq!(press("de", &close, &[SUPER, ALTGR], q), None);
        assert_eq!(press("de", &close, &[SUPER, ALTGR, SHIFT], q), None);
        let hit = press("de", &close, &[SUPER, SHIFT], q);
        assert_eq!(hit.as_deref(), Some("Super+Shift+q"));
    }
}
