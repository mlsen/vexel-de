//! Scrolling with wheels and touchpads alike.
//!
//! A wheel reports notches, a touchpad a stream of small pixel deltas (well over a hundred
//! per second). Moving a fixed number of rows per event makes lists race on a touchpad, so
//! [`ScrollAccumulator`] adds the small deltas up, hands out whole rows (or pixels) and keeps
//! the rest for the next event.
//!
//! ```ignore
//! // in the app: scroll: ScrollAccumulator (Default)
//! PointerEventKind::Axis { vertical, source, .. } => {
//!     let axis = AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
//!     // A list: 3 rows per notch, or as far as the fingers moved.
//!     let rows = self.scroll.rows(axis, row_height, 3.0);
//!     // A pixel offset: 44 px per notch (times the buffer scale if the offset is in buffer px).
//!     let px = self.scroll.pixels(axis, 44.0);
//!     // One action per notch (zoom, volume, a dialog's list).
//!     let steps = self.scroll.steps(axis);
//! }
//! ```
//! Call exactly one of them per event.

use wayland_client::protocol::wl_pointer::AxisSource;

/// What a wheel notch is worth in `wl_pointer.axis` units when the compositor sends the
/// movement of a high-resolution wheel in between two notches.
const PX_PER_NOTCH: f64 = 15.0;

/// The scrolling along one axis in one `wl_pointer` frame. Positive is down or right.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AxisInput {
    /// `wl_pointer.axis`: logical pixels.
    pub absolute: f64,
    /// `wl_pointer.axis_discrete`: whole notches.
    pub discrete: i32,
    /// `wl_pointer.axis_value120`: 120 per notch, in fractions for high-resolution wheels.
    /// Never sent together with `discrete`.
    pub value120: i32,
    /// `wl_pointer.axis_stop`: the fingers left the touchpad.
    pub stop: bool,
    /// The events come from a wheel (`wl_pointer.axis_source`).
    pub wheel: bool,
}

impl AxisInput {
    /// From the fields of smithay-client-toolkit's `AxisScroll` and the event's `source`.
    pub fn new(absolute: f64, discrete: i32, stop: bool, source: Option<AxisSource>) -> Self {
        Self {
            absolute,
            discrete,
            value120: 0,
            stop,
            wheel: matches!(source, Some(AxisSource::Wheel | AxisSource::WheelTilt)),
        }
    }
}

enum Motion {
    Notches(f64),
    Pixels(f64),
}

/// Turns [`AxisInput`]s into row, step or pixel deltas; see the [module docs](self).
/// One per axis is enough for an app: the fingers scroll one thing at a time.
#[derive(Debug, Clone, Default)]
pub struct ScrollAccumulator {
    /// Part of a row not handed out yet.
    rest: f64,
    /// Whether `rest` comes from a wheel.
    rest_from_wheel: bool,
    /// Part of the current notch a high-resolution wheel already reported in pixels.
    /// The notch itself follows as `discrete` once it is complete.
    in_notch: f64,
}

impl ScrollAccumulator {
    /// Forgets the rest, say when another list is shown.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn motion(&mut self, input: AxisInput) -> Option<Motion> {
        if input.value120 != 0 {
            self.in_notch = 0.0;
            return Some(Motion::Notches(input.value120 as f64 / 120.0));
        }
        if input.discrete != 0 {
            let notches = input.discrete as f64;
            let reported = std::mem::take(&mut self.in_notch);
            let left = if reported * notches > 0.0 {
                // Never backwards, should the compositor count more pixels per notch.
                (notches.abs() - reported.abs()).max(0.0) * notches.signum()
            } else {
                notches
            };
            return Some(Motion::Notches(left));
        }
        if input.absolute == 0.0 || !input.absolute.is_finite() {
            return None;
        }
        if input.wheel {
            let part = input.absolute / PX_PER_NOTCH;
            if part * self.in_notch < 0.0 {
                self.in_notch = 0.0;
            }
            self.in_notch += part;
            return Some(Motion::Notches(part));
        }
        self.in_notch = 0.0;
        Some(Motion::Pixels(input.absolute))
    }

    /// Whole rows to scroll by: `rows_per_notch` for a wheel notch, as many rows of `row_px`
    /// logical pixels as the fingers moved on a touchpad. What is left of a row counts
    /// towards the next event in the same direction.
    pub fn rows(&mut self, input: AxisInput, row_px: f64, rows_per_notch: f64) -> i32 {
        let rows = match self.motion(input) {
            Some(Motion::Notches(n)) => {
                if !self.rest_from_wheel {
                    self.rest = 0.0;
                }
                self.rest_from_wheel = true;
                n * rows_per_notch
            }
            Some(Motion::Pixels(px)) => {
                if self.rest_from_wheel {
                    self.rest = 0.0;
                }
                self.rest_from_wheel = false;
                px / row_px.max(1.0)
            }
            None => 0.0,
        };
        if rows * self.rest < 0.0 {
            self.rest = 0.0;
        }
        self.rest += rows;
        // Parts of a notch add up to a hair less than a whole one.
        let whole = (self.rest + 1e-6 * self.rest.signum()).trunc();
        self.rest = if input.stop { 0.0 } else { self.rest - whole };
        whole as i32
    }

    /// Whole steps for things that go one by one (zoom, volume, a short menu): one per wheel
    /// notch, or per 15 pixels on a touchpad.
    pub fn steps(&mut self, input: AxisInput) -> i32 {
        self.rows(input, PX_PER_NOTCH, 1.0)
    }

    /// Logical pixels to scroll by: `px_per_notch` for a wheel notch, exactly as far as the
    /// fingers moved on a touchpad. For offsets kept as a float; nothing is held back.
    pub fn pixels(&mut self, input: AxisInput, px_per_notch: f64) -> f64 {
        match self.motion(input) {
            Some(Motion::Notches(n)) => n * px_per_notch,
            Some(Motion::Pixels(px)) => px,
            None => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finger(px: f64) -> AxisInput {
        AxisInput::new(px, 0, false, Some(AxisSource::Finger))
    }

    fn wheel(px: f64, notches: i32) -> AxisInput {
        AxisInput::new(px, notches, false, Some(AxisSource::Wheel))
    }

    #[test]
    fn a_touchpad_moves_as_far_as_the_fingers() {
        let mut s = ScrollAccumulator::default();
        // 100 events of 1.5 px are 150 px: five rows of 30 px, not 300 rows.
        let rows: i32 = (0..100).map(|_| s.rows(finger(1.5), 30.0, 3.0)).sum();
        assert_eq!(rows, 5);
        let px: f64 = (0..100).map(|_| s.pixels(finger(-1.5), 44.0)).sum();
        assert_eq!(px, -150.0);
        // One large delta covers several rows and keeps the rest.
        assert_eq!(s.rows(finger(70.0), 30.0, 3.0), 2);
        assert_eq!(s.rows(finger(20.0), 30.0, 3.0), 1);
    }

    #[test]
    fn the_rest_is_dropped_when_the_direction_or_gesture_changes() {
        let mut s = ScrollAccumulator::default();
        assert_eq!(s.rows(finger(29.0), 30.0, 3.0), 0);
        // Back up: the 29 px down do not have to be made up for first.
        assert_eq!(s.rows(finger(-30.0), 30.0, 3.0), -1);
        assert_eq!(s.rows(finger(-29.0), 30.0, 3.0), 0);
        let stop = AxisInput::new(0.0, 0, true, Some(AxisSource::Finger));
        assert_eq!(s.rows(stop, 30.0, 3.0), 0);
        assert_eq!(s.rows(finger(-29.0), 30.0, 3.0), 0);
        s.reset();
        assert_eq!(s.rows(finger(-29.0), 30.0, 3.0), 0);
    }

    #[test]
    fn a_wheel_notch_is_a_fixed_number_of_rows() {
        let mut s = ScrollAccumulator::default();
        assert_eq!(s.rows(wheel(15.0, 1), 30.0, 3.0), 3);
        assert_eq!(s.rows(wheel(-30.0, -2), 30.0, 3.0), -6);
        assert_eq!(s.pixels(wheel(15.0, 1), 44.0), 44.0);
        assert_eq!(s.steps(wheel(15.0, 1)), 1);
        // No source and no pixels either (older compositors).
        assert_eq!(s.steps(AxisInput::new(0.0, 1, false, None)), 1);
        // A rest left by the touchpad does not change what a notch does.
        assert_eq!(s.rows(finger(29.0), 30.0, 3.0), 0);
        assert_eq!(s.rows(wheel(15.0, 1), 30.0, 3.0), 3);
        assert_eq!(s.rows(finger(2.0), 30.0, 3.0), 0);
    }

    #[test]
    fn a_high_resolution_wheel_adds_up_to_whole_notches() {
        // Up to wl_pointer v7: pixels only, the notch comes with its last part.
        let mut s = ScrollAccumulator::default();
        let mut rows = 0;
        let mut px = 0.0;
        let mut t = ScrollAccumulator::default();
        for _ in 0..3 {
            for part in 1..=8 {
                let input = wheel(1.875, i32::from(part == 8));
                rows += s.rows(input, 30.0, 3.0);
                px += t.pixels(input, 40.0);
            }
        }
        assert_eq!(rows, 9);
        assert!((px - 120.0).abs() < 1e-9, "{px}");
        // More pixels than expected per notch never scroll back.
        assert_eq!(t.pixels(wheel(20.0, 0), 45.0), 60.0);
        assert_eq!(t.pixels(wheel(5.0, 1), 45.0), 0.0);

        // From v8 on: value120.
        let v120 = |v| AxisInput {
            value120: v,
            absolute: v as f64 / 8.0,
            wheel: true,
            ..Default::default()
        };
        let mut s = ScrollAccumulator::default();
        assert_eq!((0..12).map(|_| s.steps(v120(10))).sum::<i32>(), 1);
        assert_eq!(s.rows(v120(-240), 30.0, 3.0), -6);
        assert_eq!(s.pixels(v120(60), 44.0), 22.0);
    }

    #[test]
    fn broken_values_are_ignored() {
        let mut s = ScrollAccumulator::default();
        assert_eq!(s.rows(finger(f64::NAN), 30.0, 3.0), 0);
        assert_eq!(s.rows(finger(30.0), 30.0, 3.0), 1);
        assert_eq!(s.rows(finger(2.0), 0.0, 3.0), 2);
    }
}
