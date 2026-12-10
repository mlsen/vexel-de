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
use vexel_protocol::SnapZone;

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

impl MoveSurfaceGrab {
    fn detect_edge_snap(state: &VexelState, loc: Point<f64, Logical>) -> Option<SnapZone> {
        let w = state.output_size.w as f64;
        let h = state.output_size.h as f64;
        let edge = 20.0;
        let corner = 84.0;

        if (loc.x <= edge && loc.y <= corner) || (loc.y <= edge && loc.x <= corner) {
            return Some(SnapZone::TopLeft);
        }
        if (loc.x >= w - edge && loc.y <= corner) || (loc.y <= edge && loc.x >= w - corner) {
            return Some(SnapZone::TopRight);
        }
        if loc.x <= edge && loc.y >= h - corner {
            return Some(SnapZone::BottomLeft);
        }
        if loc.x >= w - edge && loc.y >= h - corner {
            return Some(SnapZone::BottomRight);
        }
        if loc.y <= edge {
            return Some(SnapZone::Maximize);
        }
        if loc.x <= edge {
            return Some(SnapZone::Left);
        }
        if loc.x >= w - edge {
            return Some(SnapZone::Right);
        }
        None
    }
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
            data.theme.scaled_titlebar_height().max(26) as i32
        } else {
            0
        };
        let mut new_loc = (self.initial_window_location.to_f64() + delta).to_i32_round();
        // Keep titlebar reachable below top edge
        if new_loc.y < tb_h {
            new_loc.y = tb_h;
        }
        data.space.map_element(self.window.clone(), new_loc, true);
        data.snap_preview = Self::detect_edge_snap(data, event.location);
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
                if let Some(zone) = Self::detect_edge_snap(data, loc) {
                    data.snap_window(&self.window, zone);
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
    }
}

pub struct ResizeSurfaceGrab {
    pub start_data: PointerGrabStartData<VexelState>,
    pub window: Window,
    pub edges: ResizeEdges,
    pub initial_rect: Rectangle<i32, Logical>,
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

        if let Some(toplevel) = self.window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Resizing);
                state.size = Some(Size::from((new_w, new_h)));
            });
            toplevel.send_pending_configure();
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

    fn unset(&mut self, _data: &mut VexelState) {
        if let Some(toplevel) = self.window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Resizing);
            });
            toplevel.send_pending_configure();
        }
    }
}
