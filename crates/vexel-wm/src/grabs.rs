use std::time::{Duration, Instant};

use smithay::{
    backend::input::ButtonState,
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Rectangle, Serial, Size},
};

use crate::decorations::ResizeEdges;
use crate::state::{ResizeAnchor, VexelState};

const MIN_WIN_W: i32 = 280;
const MIN_WIN_H: i32 = 160;

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<VexelState>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
    pub drag_started: bool,
    pub pending_unsnap: bool,
    pub from_titlebar: bool,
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
            data.wm_cursor_override = Some(smithay::input::pointer::CursorIcon::Grabbing);
        }

        // Check `pending_unsnap` independently of `drag_started` so CSD headerbar `move_request`
        // (which enters with `drag_started: true`) also unsnaps cleanly on the first motion!
        if self.pending_unsnap {
            self.pending_unsnap = false;
            self.initial_window_location =
                data.unsnap_for_drag(&self.window, event.location, self.from_titlebar);
            self.start_data.location = event.location;
            return;
        }

        let delta = event.location - self.start_data.location;
        let tb_h = if data.window_has_ssd(&self.window) {
            data.theme.geometry.titlebar_height.max(26) as i32
        } else {
            0
        };
        let mut new_loc: Point<i32, Logical> =
            (self.initial_window_location.to_f64() + delta).to_i32_round();
        let out = data.output_at(event.location);
        let area = data.usable_work_area_for(out.as_ref());
        // Keep titlebar reachable below top edge AND above bottom taskbar!
        let min_y = area.loc.y + tb_h;
        let max_y = (area.loc.y + area.size.h - 24).max(min_y);
        new_loc.y = new_loc.y.clamp(min_y, max_y);
        data.forget_resize_anchor(&self.window);
        data.space.map_element(self.window.clone(), new_loc, true);
        // Update fractional scale when dragged onto an output with a different DPI scale
        if let Some(ref o) = out {
            data.sync_window_preferred_scale(&self.window, o);
        }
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

        if event.button == self.start_data.button && event.state == ButtonState::Released {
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
    pub button: u32,
}

impl ResizeSurfaceGrab {
    fn set_anchor(&self, data: &mut VexelState, until: Option<Serial>) {
        let rect = self.initial_rect;
        let anchor = ResizeAnchor {
            right: self.edges.left.then_some(rect.loc.x + rect.size.w),
            bottom: self.edges.top.then_some(rect.loc.y + rect.size.h),
            until,
        };
        let meta = VexelState::window_key(&self.window).and_then(|k| data.window_meta.get_mut(&k));
        if let Some(meta) = meta {
            meta.resize_anchor = (self.edges.left || self.edges.top).then_some(anchor);
        }
    }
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

        // Respect client xdg_toplevel min_size / max_size hints so left/top-edge shrinking
        // never slides the window once it hits its minimum dimensions.
        let (min_w, min_h, max_w, max_h) = self
            .window
            .toplevel()
            .map(|t| {
                smithay::wayland::compositor::with_states(t.wl_surface(), |states| {
                    let mut cached = states
                        .cached_state
                        .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
                    let cur = cached.current();
                    let raw_min_w = if cur.min_size.w > 0 {
                        cur.min_size.w
                    } else {
                        MIN_WIN_W
                    };
                    let raw_min_h = if cur.min_size.h > 0 {
                        cur.min_size.h
                    } else {
                        MIN_WIN_H
                    };
                    let max_w = if cur.max_size.w > 0 {
                        cur.max_size.w.max(120)
                    } else {
                        i32::MAX
                    };
                    let max_h = if cur.max_size.h > 0 {
                        cur.max_size.h.max(80)
                    } else {
                        i32::MAX
                    };
                    let min_w = raw_min_w.max(120).min(max_w);
                    let min_h = raw_min_h.max(80).min(max_h);
                    (min_w, min_h, max_w, max_h)
                })
            })
            .unwrap_or((MIN_WIN_W, MIN_WIN_H, i32::MAX, i32::MAX));

        let dx = (event.location.x - self.start_data.location.x).round() as i32;
        let dy = (event.location.y - self.start_data.location.y).round() as i32;

        let mut new_x = self.initial_rect.loc.x;
        let mut new_y = self.initial_rect.loc.y;
        let mut new_w = self.initial_rect.size.w;
        let mut new_h = self.initial_rect.size.h;

        if self.edges.right {
            new_w = (self.initial_rect.size.w + dx).clamp(min_w, max_w);
        }
        if self.edges.bottom {
            new_h = (self.initial_rect.size.h + dy).clamp(min_h, max_h);
        }
        if self.edges.left {
            let clamped_w = (self.initial_rect.size.w - dx).clamp(min_w, max_w);
            new_x = self.initial_rect.loc.x + (self.initial_rect.size.w - clamped_w);
            new_w = clamped_w;
        }
        if self.edges.top {
            let clamped_h = (self.initial_rect.size.h - dy).clamp(min_h, max_h);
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
        // Anchor left/top edges to the committed geometry so opposite right/bottom edge never swims
        let committed_size = self.window.geometry().size;
        let draw_x = if self.edges.left && committed_size.w > 0 {
            self.initial_rect.loc.x + (self.initial_rect.size.w - committed_size.w)
        } else {
            new_x
        };
        let draw_y = if self.edges.top && committed_size.h > 0 {
            self.initial_rect.loc.y + (self.initial_rect.size.h - committed_size.h)
        } else {
            new_y
        };
        data.space
            .map_element(self.window.clone(), Point::from((draw_x, draw_y)), true);
        // And on every commit in between and after the last motion.
        self.set_anchor(data, None);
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
        if event.button == self.button && event.state == ButtonState::Released {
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
            // Nothing to send: it was not resized at all.
            match toplevel.send_pending_configure() {
                Some(last) => self.set_anchor(data, Some(last)),
                None => data.forget_resize_anchor(&self.window),
            }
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
        if event.button == self.start_data.button && event.state == ButtonState::Released {
            if let Some(out) = data.output_by_name(&self.output_name) {
                let area = data.usable_work_area_for(Some(&out));
                if area.size.w > 0 {
                    let ratio = ((handle.current_location().x - area.loc.x as f64)
                        / area.size.w as f64) as f32;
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
