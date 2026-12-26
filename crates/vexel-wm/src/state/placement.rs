//! Keeps floating windows inside the work area of their output: on first map, when a
//! remembered floating geometry is restored and when the output changes underneath them.

use smithay::{
    desktop::Window,
    output::Output,
    utils::{Logical, Point, Rectangle, Size},
    wayland::{compositor::with_states, shell::xdg::SurfaceCachedState},
};

use super::VexelState;

/// Smallest size the compositor shrinks a window to when the client names no minimum.
const MIN_FIT_SIZE: (i32, i32) = (160, 100);
/// Height of the strip a merely "reachable" window keeps above the bottom of the work area.
const REACHABLE_STRIP: i32 = 48;

/// What the compositor draws around a window's content. Zero for client-side decorations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frame {
    /// Height of the title bar above the content.
    pub titlebar: i32,
    /// Width of the border around title bar and content.
    pub border: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// The whole window, frame included, lies inside the work area.
    Inside,
    /// The window stays where it is as long as its title bar can be reached: horizontally
    /// inside the work area, title bar below its top edge and a strip of the window above
    /// its bottom edge. A window that had to be shrunk is placed [`Placement::Inside`].
    Reachable,
}

/// Fits a floating window into the work area `area`. `content` is the window without its
/// frame (what the client draws; its location is the location in the space).
///
/// A window that is larger than the work area is shrunk to it, but never below `min_size`.
/// One that does not fit even then is aligned to the top left of the work area, so that
/// its title bar stays reachable. A window that fits keeps its size and is only moved as
/// far as `placement` asks for.
pub fn fit_floating_rect(
    area: Rectangle<i32, Logical>,
    content: Rectangle<i32, Logical>,
    frame: Frame,
    min_size: Size<i32, Logical>,
    placement: Placement,
) -> Rectangle<i32, Logical> {
    let avail_w = area.size.w - frame.border * 2;
    let avail_h = area.size.h - frame.titlebar - frame.border * 2;
    let oversize = content.size.w > avail_w || content.size.h > avail_h;
    let shrink = |len: i32, avail: i32, min: i32| {
        if len > avail {
            avail.max(min).min(len)
        } else {
            len
        }
    };
    let size = Size::from((
        shrink(content.size.w, avail_w, min_size.w),
        shrink(content.size.h, avail_h, min_size.h),
    ));

    let right = area.loc.x + area.size.w;
    let bottom = area.loc.y + area.size.h;
    let (min, max): (Point<i32, Logical>, Point<i32, Logical>) =
        if oversize || placement == Placement::Inside {
            (
                (
                    area.loc.x + frame.border,
                    area.loc.y + frame.titlebar + frame.border,
                )
                    .into(),
                (
                    right - frame.border - size.w,
                    bottom - frame.border - size.h,
                )
                    .into(),
            )
        } else {
            (
                (area.loc.x, area.loc.y + frame.titlebar).into(),
                (right - size.w, bottom - REACHABLE_STRIP).into(),
            )
        };
    // `max < min` when the window is larger than the work area: the top left wins.
    let loc = Point::from((
        content.loc.x.clamp(min.x, max.x.max(min.x)),
        content.loc.y.clamp(min.y, max.y.max(min.y)),
    ));
    Rectangle::new(loc, size)
}

impl VexelState {
    /// The frame the compositor draws around `window` (none for client-side decorations).
    pub fn window_frame(&self, window: &Window) -> Frame {
        if self.window_has_ssd(window) {
            Frame {
                titlebar: self.theme.geometry.titlebar_height.max(26) as i32,
                border: self.theme.geometry.border_width.max(1) as i32,
            }
        } else {
            Frame::default()
        }
    }

    /// The size `window` is never shrunk below: the client's `xdg_toplevel` minimum size,
    /// or a small default where it names none.
    pub fn window_min_fit_size(window: &Window) -> Size<i32, Logical> {
        let client_min = window
            .toplevel()
            .map(|t| {
                with_states(t.wl_surface(), |states| {
                    states
                        .cached_state
                        .get::<SurfaceCachedState>()
                        .current()
                        .min_size
                })
            })
            .unwrap_or_default();
        Size::from((
            client_min.w.max(MIN_FIT_SIZE.0),
            client_min.h.max(MIN_FIT_SIZE.1),
        ))
    }

    /// [`fit_floating_rect`] for `window` on `output`: where and how large the window
    /// should be if it is to float at `content` there.
    pub fn fit_floating_window(
        &self,
        window: &Window,
        output: Option<&Output>,
        content: Rectangle<i32, Logical>,
        placement: Placement,
    ) -> Rectangle<i32, Logical> {
        fit_floating_rect(
            self.usable_work_area_for(output),
            content,
            self.window_frame(window),
            Self::window_min_fit_size(window),
            placement,
        )
    }

    pub(super) fn refit_visible_floating_window(
        &mut self,
        window: &Window,
        previous: Rectangle<i32, Logical>,
        area: Rectangle<i32, Logical>,
    ) {
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        let size = window.geometry().size;
        if size.is_empty()
            || !previous.contains(loc)
            || Self::window_key(window)
                .and_then(|key| self.window_meta.get(&key))
                .is_some_and(|meta| meta.pending_location.is_some() || meta.resize_anchor.is_some())
        {
            return;
        }

        // The client may still be drawing the size requested on its first commit.
        let size = window
            .toplevel()
            .and_then(|top| {
                top.with_pending_state(|state| state.size)
                    .filter(|&wanted| Some(wanted) != top.current_state().size)
            })
            .unwrap_or(size);
        let rect = Rectangle::new(loc, size);
        let frame = self.window_frame(window);
        let min = Self::window_min_fit_size(window);
        // Leave deliberately off-screen windows and windows spanning outputs alone.
        if fit_floating_rect(previous, rect, frame, min, Placement::Inside) != rect {
            return;
        }
        let fitted = fit_floating_rect(area, rect, frame, min, Placement::Inside);
        if fitted.size != size {
            Self::request_floating_size(window, fitted.size);
        }
        if fitted.loc != loc {
            self.relocate_window(window, fitted.loc);
        }
    }

    /// Asks the client of a floating window for `size`. A no-op if that is the size it
    /// was last asked for.
    pub fn request_floating_size(window: &Window, size: Size<i32, Logical>) {
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.size = Some(size);
            });
            toplevel.send_pending_configure();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSD: Frame = Frame {
        titlebar: 30,
        border: 1,
    };

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// The work area of a small, scaled screen.
    fn area() -> Rectangle<i32, Logical> {
        rect(0, 0, 1098, 686)
    }

    /// The client names no minimum size.
    fn no_min() -> Size<i32, Logical> {
        Size::from(MIN_FIT_SIZE)
    }

    /// The window with its frame, as the user sees it.
    fn outer(content: Rectangle<i32, Logical>, frame: Frame) -> Rectangle<i32, Logical> {
        rect(
            content.loc.x - frame.border,
            content.loc.y - frame.titlebar - frame.border,
            content.size.w + frame.border * 2,
            content.size.h + frame.titlebar + frame.border * 2,
        )
    }

    fn contains(area: Rectangle<i32, Logical>, inner: Rectangle<i32, Logical>) -> bool {
        inner.loc.x >= area.loc.x
            && inner.loc.y >= area.loc.y
            && inner.loc.x + inner.size.w <= area.loc.x + area.size.w
            && inner.loc.y + inner.size.h <= area.loc.y + area.size.h
    }

    #[test]
    fn a_window_larger_than_the_work_area_is_shrunk_into_it() {
        // The mail client on a small, scaled screen: 1220x771 including the title bar
        // on a work area of 1098x686.
        let wanted = rect(48, 66, 1220, 741);
        let fitted = fit_floating_rect(area(), wanted, SSD, no_min(), Placement::Inside);
        assert_eq!(fitted, rect(1, 31, 1096, 654));
        assert_eq!(outer(fitted, SSD), area());

        // Client-side decorations: nothing of the compositor's to make room for.
        let csd = fit_floating_rect(
            area(),
            wanted,
            Frame::default(),
            no_min(),
            Placement::Inside,
        );
        assert_eq!(csd, area());
    }

    #[test]
    fn only_the_dimension_that_is_too_large_shrinks() {
        let fitted = fit_floating_rect(
            area(),
            rect(48, 66, 1400, 400),
            SSD,
            no_min(),
            Placement::Inside,
        );
        assert_eq!(fitted.size, Size::from((1096, 400)));
        assert_eq!(fitted.loc, Point::from((1, 66)));
    }

    #[test]
    fn a_window_that_fits_keeps_its_size_and_is_moved_inside() {
        let fine = rect(48, 66, 800, 500);
        assert_eq!(
            fit_floating_rect(area(), fine, SSD, no_min(), Placement::Inside),
            fine
        );

        // Hanging over the right and the bottom edge: pushed back just far enough.
        let fitted = fit_floating_rect(
            area(),
            rect(600, 400, 800, 500),
            SSD,
            no_min(),
            Placement::Inside,
        );
        assert_eq!(fitted, rect(297, 185, 800, 500));
        assert!(contains(area(), outer(fitted, SSD)));

        // Above and left of the work area (a panel at the top, a second output).
        let area = rect(1920, 40, 1280, 680);
        let fitted =
            fit_floating_rect(area, rect(0, 0, 800, 500), SSD, no_min(), Placement::Inside);
        assert_eq!(fitted, rect(1921, 71, 800, 500));
    }

    #[test]
    fn the_minimum_size_wins_over_the_work_area() {
        let min = Size::from((1200, 400));
        let fitted = fit_floating_rect(
            area(),
            rect(300, 200, 1400, 900),
            SSD,
            min,
            Placement::Inside,
        );
        // Not below the minimum width; the height still shrinks to the work area.
        assert_eq!(fitted.size, Size::from((1200, 654)));
        // Top left of the work area, so the title bar and its buttons' side stay reachable.
        assert_eq!(fitted.loc, Point::from((1, 31)));

        // A window that is already smaller than the stated minimum is never grown.
        let small = rect(10, 40, 300, 200);
        assert_eq!(
            fit_floating_rect(
                area(),
                small,
                SSD,
                Size::from((500, 500)),
                Placement::Inside
            ),
            small
        );
    }

    #[test]
    fn a_reachable_window_is_only_moved_as_far_as_its_title_bar_needs() {
        // Dragged half below the bottom edge on purpose: stays.
        let low = rect(100, 500, 800, 500);
        assert_eq!(
            fit_floating_rect(area(), low, SSD, no_min(), Placement::Reachable),
            low
        );

        // The output shrank: the title bar comes back, the size is kept.
        let lost = rect(1500, 900, 800, 500);
        let fitted = fit_floating_rect(area(), lost, SSD, no_min(), Placement::Reachable);
        assert_eq!(fitted, rect(298, 638, 800, 500));

        // Title bar above the work area: pulled down below its top edge.
        let high = rect(-50, -20, 800, 500);
        let fitted = fit_floating_rect(area(), high, SSD, no_min(), Placement::Reachable);
        assert_eq!(fitted.loc, Point::from((0, 30)));
    }

    #[test]
    fn a_reachable_window_larger_than_the_work_area_is_shrunk_and_placed_inside() {
        // Scale went up: the work area is now smaller than the window.
        let fitted = fit_floating_rect(
            area(),
            rect(200, 300, 1600, 900),
            SSD,
            no_min(),
            Placement::Reachable,
        );
        assert_eq!(outer(fitted, SSD), area());
    }

    #[test]
    fn a_window_without_a_size_yet_is_left_alone() {
        // Not mapped yet (no buffer): nothing to shrink, and a degenerate work area
        // must not produce a negative size either.
        let unmapped = rect(48, 66, 0, 0);
        assert_eq!(
            fit_floating_rect(area(), unmapped, SSD, no_min(), Placement::Reachable),
            unmapped
        );
        let tiny = rect(0, 0, 100, 60);
        let fitted =
            fit_floating_rect(tiny, rect(0, 0, 800, 500), SSD, no_min(), Placement::Inside);
        assert_eq!(fitted.size, no_min());
        assert_eq!(fitted.loc, Point::from((1, 31)));
    }
}
