//! Fractional scaling for VEXEL's own client surfaces
//! (`wp_fractional_scale_v1` + `wp_viewporter`).
//!
//! With only integer `wl_surface.set_buffer_scale`, an app on a 1.75 output
//! renders at 2x and the compositor shrinks the buffer by 0.875, which blurs
//! every glyph and makes "1:1" views wrong. With these protocols the app
//! renders exactly `round(logical size × preferred scale)` pixels, attaches
//! them with buffer scale 1 and tells the compositor the logical size through
//! a viewport, so the buffer maps 1:1 onto output pixels.
//!
//! Usage per app:
//! 1. `FractionalScaling::bind(&globals, &qh)` once.
//! 2. `scaling.surface(&wl_surface, &qh)` per surface → [`SurfaceScale`].
//! 3. Forward `CompositorHandler::scale_factor_changed` to
//!    [`SurfaceScale::set_integer_scale`] (used without the protocols).
//! 4. Implement [`FractionalScaleHandler`] (redraw on change) and invoke
//!    `vexel_ui::delegate_fractional_scale!(App);`.
//! 5. Render into [`SurfaceScale::buffer_size`] at [`SurfaceScale::factor`],
//!    then call [`SurfaceScale::apply`] before `attach`/`commit`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

pub use wayland_client;

/// Called when the compositor changes a surface's preferred fractional scale.
pub trait FractionalScaleHandler {
    fn fractional_scale_changed(&mut self, surface: &WlSurface, factor: f64);
}

/// Bound globals; cheap to keep around, `None` members mean "not offered".
#[derive(Debug, Default)]
pub struct FractionalScaling {
    manager: Option<WpFractionalScaleManagerV1>,
    viewporter: Option<WpViewporter>,
}

/// Per-surface user data of `wp_fractional_scale_v1`.
#[derive(Debug)]
pub struct SurfaceScaleData {
    surface: WlSurface,
    /// Preferred scale in 1/120 units; 0 until the compositor sent one.
    preferred_120: Arc<AtomicU32>,
}

/// The scale state of one surface.
#[derive(Debug)]
pub struct SurfaceScale {
    fractional: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    preferred_120: Arc<AtomicU32>,
    integer: u32,
}

impl FractionalScaling {
    pub fn bind<D>(globals: &GlobalList, qh: &QueueHandle<D>) -> Self
    where
        D: Dispatch<WpFractionalScaleManagerV1, ()> + Dispatch<WpViewporter, ()> + 'static,
    {
        Self {
            manager: globals.bind(qh, 1..=1, ()).ok(),
            viewporter: globals.bind(qh, 1..=1, ()).ok(),
        }
    }

    /// Whether the compositor offers both protocols.
    pub fn available(&self) -> bool {
        self.manager.is_some() && self.viewporter.is_some()
    }

    pub fn surface<D>(&self, surface: &WlSurface, qh: &QueueHandle<D>) -> SurfaceScale
    where
        D: Dispatch<WpFractionalScaleV1, SurfaceScaleData> + Dispatch<WpViewport, ()> + 'static,
    {
        let preferred_120 = Arc::new(AtomicU32::new(0));
        let (fractional, viewport) = match (&self.manager, &self.viewporter) {
            (Some(manager), Some(viewporter)) => (
                Some(manager.get_fractional_scale(
                    surface,
                    qh,
                    SurfaceScaleData {
                        surface: surface.clone(),
                        preferred_120: preferred_120.clone(),
                    },
                )),
                Some(viewporter.get_viewport(surface, qh, ())),
            ),
            _ => (None, None),
        };
        SurfaceScale {
            fractional,
            viewport,
            preferred_120,
            integer: 1,
        }
    }
}

impl SurfaceScale {
    /// A scale for surfaces without protocol support (always integer).
    pub fn integer_only() -> Self {
        Self {
            fractional: None,
            viewport: None,
            preferred_120: Arc::new(AtomicU32::new(0)),
            integer: 1,
        }
    }

    /// Starts from an integer scale already known (e.g. the output's), used
    /// until the compositor sends a fractional one.
    pub fn with_integer_scale(mut self, scale: i32) -> Self {
        self.set_integer_scale(scale);
        self
    }

    /// Records `wl_surface.preferred_buffer_scale` / output scale. Returns true
    /// if that changes [`Self::factor`] (i.e. only without fractional scale).
    pub fn set_integer_scale(&mut self, scale: i32) -> bool {
        let scale = scale.clamp(1, 4) as u32;
        if scale == self.integer {
            return false;
        }
        let before = self.factor();
        self.integer = scale;
        self.factor() != before
    }

    /// Whether buffers are sized by the fractional scale (and a viewport).
    pub fn is_fractional(&self) -> bool {
        self.viewport.is_some() && self.preferred_120.load(Ordering::Relaxed) != 0
    }

    /// Physical pixels per logical pixel for rendering.
    pub fn factor(&self) -> f64 {
        let p = self.preferred_120.load(Ordering::Relaxed);
        if self.viewport.is_some() && p != 0 {
            f64::from(p) / 120.0
        } else {
            f64::from(self.integer)
        }
    }

    /// Buffer size in pixels for a surface of `w`×`h` logical pixels.
    pub fn buffer_size(&self, w: u32, h: u32) -> (u32, u32) {
        buffer_size_for(self.factor(), w, h, self.is_fractional())
    }

    /// Declares how the next attached buffer maps onto the surface. Call
    /// before `attach` + `commit`, with the logical size used for
    /// [`Self::buffer_size`].
    pub fn apply(&self, surface: &WlSurface, w: u32, h: u32) {
        match &self.viewport {
            Some(viewport) if self.is_fractional() => {
                surface.set_buffer_scale(1);
                viewport.set_destination(w.max(1) as i32, h.max(1) as i32);
            }
            Some(viewport) => {
                // -1/-1 unsets the destination: back to plain buffer scale.
                viewport.set_destination(-1, -1);
                surface.set_buffer_scale(self.integer as i32);
            }
            None => surface.set_buffer_scale(self.integer as i32),
        }
    }
}

impl Drop for SurfaceScale {
    fn drop(&mut self) {
        if let Some(f) = self.fractional.take() {
            f.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
    }
}

fn buffer_size_for(factor: f64, w: u32, h: u32, fractional: bool) -> (u32, u32) {
    if fractional {
        // The protocol's rounding: half away from zero.
        let px = |v: u32| ((f64::from(v) * factor).round() as u32).max(1);
        (px(w), px(h))
    } else {
        let s = factor as u32;
        ((w * s).max(1), (h * s).max(1))
    }
}

impl<D> Dispatch<WpFractionalScaleManagerV1, (), D> for FractionalScaling
where
    D: Dispatch<WpFractionalScaleManagerV1, ()>,
{
    fn event(
        _: &mut D,
        _: &WpFractionalScaleManagerV1,
        _: <WpFractionalScaleManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
    }
}

impl<D> Dispatch<WpViewporter, (), D> for FractionalScaling
where
    D: Dispatch<WpViewporter, ()>,
{
    fn event(
        _: &mut D,
        _: &WpViewporter,
        _: <WpViewporter as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
    }
}

impl<D> Dispatch<WpViewport, (), D> for FractionalScaling
where
    D: Dispatch<WpViewport, ()>,
{
    fn event(
        _: &mut D,
        _: &WpViewport,
        _: <WpViewport as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
    }
}

impl<D> Dispatch<WpFractionalScaleV1, SurfaceScaleData, D> for FractionalScaling
where
    D: Dispatch<WpFractionalScaleV1, SurfaceScaleData> + FractionalScaleHandler,
{
    fn event(
        state: &mut D,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        data: &SurfaceScaleData,
        _: &Connection,
        _: &QueueHandle<D>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if data.preferred_120.swap(scale, Ordering::Relaxed) != scale {
                state.fractional_scale_changed(&data.surface, f64::from(scale) / 120.0);
            }
        }
    }
}

/// Routes the fractional-scale and viewporter objects of `$ty` to
/// [`FractionalScaling`]; `$ty` must implement [`FractionalScaleHandler`].
#[macro_export]
macro_rules! delegate_fractional_scale {
    ($ty:ty) => {
        $crate::fractional::wayland_client::delegate_dispatch!($ty: [
            $crate::fractional::protocols::WpFractionalScaleManagerV1: ()
        ] => $crate::fractional::FractionalScaling);
        $crate::fractional::wayland_client::delegate_dispatch!($ty: [
            $crate::fractional::protocols::WpViewporter: ()
        ] => $crate::fractional::FractionalScaling);
        $crate::fractional::wayland_client::delegate_dispatch!($ty: [
            $crate::fractional::protocols::WpViewport: ()
        ] => $crate::fractional::FractionalScaling);
        $crate::fractional::wayland_client::delegate_dispatch!($ty: [
            $crate::fractional::protocols::WpFractionalScaleV1: $crate::fractional::SurfaceScaleData
        ] => $crate::fractional::FractionalScaling);
    };
}

/// Protocol types used by [`delegate_fractional_scale!`].
pub mod protocols {
    pub use wayland_protocols::wp::fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::WpFractionalScaleV1,
    };
    pub use wayland_protocols::wp::viewporter::client::{
        wp_viewport::WpViewport, wp_viewporter::WpViewporter,
    };
}

#[cfg(test)]
mod tests {
    use super::buffer_size_for;

    #[test]
    fn fractional_buffer_rounds_per_protocol() {
        assert_eq!(buffer_size_for(1.75, 960, 651, true), (1680, 1139));
        assert_eq!(buffer_size_for(1.25, 3, 3, true), (4, 4));
        assert_eq!(buffer_size_for(2.0, 960, 651, false), (1920, 1302));
        assert_eq!(buffer_size_for(1.0, 0, 0, false), (1, 1));
    }
}
