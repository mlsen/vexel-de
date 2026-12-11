use std::time::{Duration, Instant};

use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
        GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab, PointerInnerHandle,
        RelativeMotionEvent,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Rectangle, Size},
};

use crate::decorations::ResizeEdges;
use crate::state::VexelState;

const BTN_LEFT: u32 = 0x110;
const MIN_WIN_W: i32 = 280;
const MIN_WIN_H: i32 = 160;

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<VexelState>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
    pub drag_started: bool,
    pub pending_unsnap: bool,
}

impl PointerGrab<VexelState> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        data.pointer_location = event.location;

        let delta = event.location - self.start_data.location;
        if !self.drag_started {
            if delta.x.hypot(delta.y) < 6.0 {
                return;
            }
            self.drag_started = true;
            if self.pending_unsnap {
                self.pending_unsnap = false;
                self.initial_window_location = data.unsnap_for_drag(&self.window, event.location);
                self.start_data.location = event.location;
                return;
            }
        }

        let delta = event.location - self.start_data.location;
        let tb_h = if data.window_has_ssd(&self.window) {
            data.theme.geometry.titlebar_height.max(26) as i32
        } else {
            0
        };
        let mut new_loc = (self.initial_window_location.to_f64() + delta).to_i32_round();
        let out = data.output_at(event.location);
        let out_top = data.output_geometry_or_default(out.as_ref()).loc.y;
        // Keep titlebar reachable below the output's top edge
        if new_loc.y < out_top + tb_h {
            new_loc.y = out_top + tb_h;
        }
        data.space.map_element(self.window.clone(), new_loc, true);
        data.snap_preview = data.detect_edge_snap(event.location);
    }

    fn relative_motion(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        if !handle.current_pressed().contains(&BTN_LEFT) {
            let loc = handle.current_location();
            let did_drag = self.drag_started;
            data.snap_preview = None;
            handle.unset_grab(self, data, event.serial, event.time, true);
            if did_drag {
                if let Some((out_name, zone)) = data.detect_edge_snap(loc) {
                    let out = data.output_by_name(&out_name);
                    data.snap_window_on_output(&self.window, out.as_ref(), zone);
                }
            }
        }
    }

    fn axis(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut VexelState, handle: &mut PointerInnerHandle<'_, VexelState>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<VexelState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut VexelState) {
        data.snap_preview = None;
        data.wm_cursor_override = None;
    }
}

pub struct ResizeSurfaceGrab {
    pub start_data: PointerGrabStartData<VexelState>,
    pub window: Window,
    pub edges: ResizeEdges,
    pub initial_rect: Rectangle<i32, Logical>,
    pub last_sent_size: Size<i32, Logical>,
    pub pending_size: Size<i32, Logical>,
    pub last_configure: Instant,
}

impl PointerGrab<VexelState> for ResizeSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        data.pointer_location = event.location;

        let dx = (event.location.x - self.start_data.location.x).round() as i32;
        let dy = (event.location.y - self.start_data.location.y).round() as i32;

        let mut new_x = self.initial_rect.loc.x;
        let mut new_y = self.initial_rect.loc.y;
        let mut new_w = self.initial_rect.size.w;
        let mut new_h = self.initial_rect.size.h;

        if self.edges.right {
            new_w = (self.initial_rect.size.w + dx).max(MIN_WIN_W);
        }
        if self.edges.bottom {
            new_h = (self.initial_rect.size.h + dy).max(MIN_WIN_H);
        }
        if self.edges.left {
            let clamped_w = (self.initial_rect.size.w - dx).max(MIN_WIN_W);
            new_x = self.initial_rect.loc.x + (self.initial_rect.size.w - clamped_w);
            new_w = clamped_w;
        }
        if self.edges.top {
            let clamped_h = (self.initial_rect.size.h - dy).max(MIN_WIN_H);
            new_y = self.initial_rect.loc.y + (self.initial_rect.size.h - clamped_h);
            new_h = clamped_h;
        }

        let next_size = Size::from((new_w, new_h));
        self.pending_size = next_size;

        // Coalesce resize configures to <= ~120 Hz so high-rate pointer motion doesn't flood clients
        if next_size != self.last_sent_size
            && self.last_configure.elapsed() >= Duration::from_millis(8)
        {
            if let Some(toplevel) = self.window.toplevel() {
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Resizing);
                    state.size = Some(next_size);
                });
                toplevel.send_pending_configure();
            }
            self.last_sent_size = next_size;
            self.last_configure = Instant::now();
        }
        data.space
            .map_element(self.window.clone(), Point::from((new_x, new_y)), true);
    }

    fn relative_motion(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if !handle.current_pressed().contains(&BTN_LEFT) {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut VexelState, handle: &mut PointerInnerHandle<'_, VexelState>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<VexelState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut VexelState) {
        data.wm_cursor_override = None;
        if let Some(toplevel) = self.window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Resizing);
                if self.pending_size != self.last_sent_size {
                    state.size = Some(self.pending_size);
                }
            });
            toplevel.send_pending_configure();
        }
    }
}

/// Interactive grab for dragging the shared divider between Left + Right snapped windows.
pub struct SnapDividerGrab {
    pub start_data: PointerGrabStartData<VexelState>,
    pub output_name: String,
    pub last_update: Instant,
}

impl PointerGrab<VexelState> for SnapDividerGrab {
    fn motion(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        data.pointer_location = event.location;
        data.snap_divider_hovered = Some(self.output_name.clone());

        if self.last_update.elapsed() < Duration::from_millis(10) {
            return;
        }
        if let Some(out) = data.output_by_name(&self.output_name) {
            let area = data.usable_work_area_for(Some(&out));
            if area.size.w > 0 {
                let ratio = ((event.location.x - area.loc.x as f64) / area.size.w as f64) as f32;
                data.set_snap_split_ratio(&self.output_name, ratio);
                self.last_update = Instant::now();
            }
        }
    }

    fn relative_motion(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if !handle.current_pressed().contains(&BTN_LEFT) {
            if let Some(out) = data.output_by_name(&self.output_name) {
                let area = data.usable_work_area_for(Some(&out));
                if area.size.w > 0 {
                    let ratio =
                        ((handle.current_location().x - area.loc.x as f64) / area.size.w as f64)
                            as f32;
                    data.set_snap_split_ratio(&self.output_name, ratio);
                }
            }
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut VexelState, handle: &mut PointerInnerHandle<'_, VexelState>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut VexelState,
        handle: &mut PointerInnerHandle<'_, VexelState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &PointerGrabStartData<VexelState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut VexelState) {
        data.wm_cursor_override = None;
        data.snap_divider_hovered = None;
    }
}
