//! Night Light in the renderer, for outputs whose CRTC has no gamma LUT.
//!
//! Normally Night Light programs the display controller's gamma LUT (no rendering cost).
//! virtio-gpu, simpledrm and some ARM display controllers expose no LUT, so there the
//! compositor draws one full-output element on top of the frame whose blend function
//! multiplies the framebuffer with the colour gains (`dst * gains`). That is the same
//! per-channel scaling `build_gamma_lut` writes into the LUT.

use smithay::backend::renderer::{
    element::{Element, Id, Kind, RenderElement},
    gles::{ffi, GlesError, GlesFrame, GlesRenderer},
    utils::CommitCounter,
    Color32F,
};
use smithay::utils::{Buffer, Physical, Rectangle, Scale, Size, Transform};

/// Per-output tint state: keeps the element id stable and bumps the commit counter only
/// when the gains or the output size change, so the damage tracker repaints just then.
#[derive(Debug)]
pub struct NightLightTint {
    id: Id,
    commit: CommitCounter,
    gains: [f32; 3],
    size: Size<i32, Physical>,
}

impl Default for NightLightTint {
    fn default() -> Self {
        Self {
            id: Id::new(),
            commit: CommitCounter::default(),
            gains: [1.0; 3],
            size: Size::default(),
        }
    }
}

impl NightLightTint {
    /// The element for this frame, or `None` when the gains are neutral.
    pub fn element(
        &mut self,
        size: Size<i32, Physical>,
        gains: [f32; 3],
    ) -> Option<NightLightTintElement> {
        if gains.iter().all(|g| *g >= 1.0) || size.w <= 0 || size.h <= 0 {
            return None;
        }
        if gains != self.gains || size != self.size {
            self.gains = gains;
            self.size = size;
            self.commit.increment();
        }
        Some(NightLightTintElement {
            id: self.id.clone(),
            commit: self.commit,
            geometry: Rectangle::from_size(size),
            color: Color32F::new(gains[0], gains[1], gains[2], 1.0),
        })
    }
}

#[derive(Debug, Clone)]
pub struct NightLightTintElement {
    id: Id,
    commit: CommitCounter,
    geometry: Rectangle<i32, Physical>,
    color: Color32F,
}

impl Element for NightLightTintElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        let size = self.geometry.size.to_f64().to_logical(1.0);
        Rectangle::from_size(self.geometry.size)
            .to_f64()
            .to_logical(1.0)
            .to_buffer(1.0, Transform::Normal, &size)
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for NightLightTintElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        if damage.is_empty() {
            return Ok(());
        }
        // result = src * dst + dst * 0 → every channel of the frame scaled by its gain
        // (alpha: 1 * dst_alpha, unchanged). The inherent `GlesFrame::draw_solid` leaves the
        // blend state alone; smithay expects ONE / ONE_MINUS_SRC_ALPHA back afterwards.
        frame.with_context(|gl| unsafe {
            gl.Enable(ffi::BLEND);
            gl.BlendFunc(ffi::DST_COLOR, ffi::ZERO);
        })?;
        let res = GlesFrame::draw_solid(frame, dst, damage, self.color);
        frame.with_context(|gl| unsafe {
            gl.BlendFunc(ffi::ONE, ffi::ONE_MINUS_SRC_ALPHA);
        })?;
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_bumps_commit_only_on_change() {
        let mut tint = NightLightTint::default();
        let size = Size::from((1920, 1080));
        assert!(tint.element(size, [1.0, 1.0, 1.0]).is_none());
        let a = tint.element(size, [1.0, 0.8, 0.6]).unwrap();
        let b = tint.element(size, [1.0, 0.8, 0.6]).unwrap();
        assert_eq!(a.current_commit(), b.current_commit());
        assert_eq!(a.id(), b.id());
        let c = tint.element(size, [1.0, 0.7, 0.5]).unwrap();
        assert_ne!(b.current_commit(), c.current_commit());
        let d = tint
            .element(Size::from((2560, 1440)), [1.0, 0.7, 0.5])
            .unwrap();
        assert_ne!(c.current_commit(), d.current_commit());
        assert_eq!(d.geometry(Scale::from(1.0)).size, Size::from((2560, 1440)));
    }
}
