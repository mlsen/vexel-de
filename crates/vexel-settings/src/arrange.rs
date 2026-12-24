//! Where a monitor goes when it is moved to one side of the others.

use vexel_protocol::OutputInfo;

/// The position of monitor `moved` at the side `(dx, dy)` of all others: `(-1, 0)` left,
/// `(1, 0)` right, `(0, -1)` above, `(0, 1)` below. It touches the outermost monitor there;
/// if several reach equally far, the one closest to where it stands now. `None` if there is
/// no other monitor.
pub fn beside_all_others(
    outputs: &[OutputInfo],
    moved: usize,
    (dx, dy): (i8, i8),
) -> Option<(i32, i32)> {
    let out = outputs.get(moved)?;
    let others = outputs.iter().enumerate().filter(|(i, _)| *i != moved);
    // How far a monitor reaches to that side, and how far off it is along the edge.
    let rank = |o: &OutputInfo| {
        let (reach, off) = match (dx, dy) {
            (-1, 0) => (-o.x, o.y - out.y),
            (1, 0) => (o.x + o.logical_width, o.y - out.y),
            (0, -1) => (-o.y, o.x - out.x),
            _ => (o.y + o.logical_height, o.x - out.x),
        };
        (-reach, off.abs())
    };
    let (_, anchor) = others.min_by_key(|(_, o)| rank(o))?;
    Some(match (dx, dy) {
        (-1, 0) => (anchor.x - out.logical_width, anchor.y),
        (1, 0) => (anchor.x + anchor.logical_width, anchor.y),
        (0, -1) => (anchor.x, anchor.y - out.logical_height),
        _ => (anchor.x, anchor.y + anchor.logical_height),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(x: i32, y: i32, w: i32, h: i32) -> OutputInfo {
        OutputInfo {
            name: format!("{x},{y}"),
            width: w,
            height: h,
            logical_width: w,
            logical_height: h,
            x,
            y,
            scale: 1.0,
            refresh_mhz: 60_000,
            transform: Default::default(),
            primary: false,
            available_modes: Vec::new(),
        }
    }

    #[test]
    fn a_moved_monitor_covers_none_of_the_others() {
        let outputs = [
            monitor(0, 0, 1920, 1080),
            monitor(1920, 0, 2560, 1440),
            monitor(4480, 200, 1080, 1920),
        ];
        for moved in 0..outputs.len() {
            for side in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let (x, y) = beside_all_others(&outputs, moved, side).unwrap();
                let m = &outputs[moved];
                for (i, o) in outputs.iter().enumerate().filter(|(i, _)| *i != moved) {
                    let apart = x + m.logical_width <= o.x
                        || o.x + o.logical_width <= x
                        || y + m.logical_height <= o.y
                        || o.y + o.logical_height <= y;
                    assert!(apart, "{moved} to {side:?} covers {i}");
                }
            }
        }
        // The third one goes to the right of the second, not on top of it.
        assert_eq!(beside_all_others(&outputs, 2, (1, 0)), Some((4480, 0)));
        assert_eq!(beside_all_others(&outputs, 2, (-1, 0)), Some((-1080, 0)));
    }

    #[test]
    fn above_goes_on_top_of_the_closest_of_equal_monitors() {
        let outputs = [
            monitor(0, 0, 1920, 1080),
            monitor(1920, 0, 1920, 1080),
            monitor(3840, 0, 1920, 1080),
        ];
        assert_eq!(beside_all_others(&outputs, 2, (0, -1)), Some((1920, -1080)));
        assert_eq!(beside_all_others(&outputs[..1], 0, (1, 0)), None);
    }
}
