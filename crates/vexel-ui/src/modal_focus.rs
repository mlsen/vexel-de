//! Keyboard focus for [`draw_confirm_modal`](crate::draw_confirm_modal): which button Enter
//! presses, shown by a ring.
//!
//! ```ignore
//! // when the dialog opens:
//! self.focus = ModalFocus::initial(destructive);
//! // in the key handler while it is open:
//! match self.focus.handle_keysym(sym.raw()) {
//!     ModalKey::Confirm => self.execute(),
//!     ModalKey::Cancel => self.close_dialog(),
//!     ModalKey::Moved => self.dirty = true,
//!     ModalKey::Ignored => {}
//! }
//! // after draw_confirm_modal:
//! focus.draw(canvas, confirm_rect, cancel_rect, scale, theme);
//! ```

use vexel_protocol::Theme;

use crate::{Canvas, Color, UiRect};

/// The focused button of a confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalFocus {
    Cancel,
    Confirm,
}

/// What a key does in a confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalKey {
    Confirm,
    Cancel,
    /// The focus moved; draw again.
    Moved,
    Ignored,
}

impl ModalFocus {
    /// Where the focus starts: on Cancel for what cannot be undone, so that Enter alone never
    /// does it.
    pub fn initial(destructive: bool) -> Self {
        if destructive {
            Self::Cancel
        } else {
            Self::Confirm
        }
    }

    /// Handles an XKB keysym (`Keysym::raw()`): Tab and the arrows move the focus, Enter and
    /// Space press the focused button, Escape cancels.
    pub fn handle_keysym(&mut self, keysym: u32) -> ModalKey {
        let next = match keysym {
            // Return, KP_Enter, space
            0xff0d | 0xff8d | 0x20 => {
                return match self {
                    Self::Confirm => ModalKey::Confirm,
                    Self::Cancel => ModalKey::Cancel,
                }
            }
            0xff1b => return ModalKey::Cancel,
            // Tab, ISO_Left_Tab
            0xff09 | 0xfe20 => match self {
                Self::Confirm => Self::Cancel,
                Self::Cancel => Self::Confirm,
            },
            // Left, Right: Cancel is the left button.
            0xff51 => Self::Cancel,
            0xff53 => Self::Confirm,
            _ => return ModalKey::Ignored,
        };
        if next == *self {
            return ModalKey::Ignored;
        }
        *self = next;
        ModalKey::Moved
    }

    /// Draws the ring around the focused one of the two rects that `draw_confirm_modal`
    /// returned.
    pub fn draw(
        self,
        canvas: &mut Canvas,
        confirm: UiRect,
        cancel: UiRect,
        scale: f32,
        theme: &Theme,
    ) {
        let r = match self {
            Self::Confirm => confirm,
            Self::Cancel => cancel,
        };
        let ring = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let gap = 3.0 * scale;
        canvas.stroke_rounded_rect(
            r.x - gap,
            r.y - gap,
            r.w + gap * 2.0,
            r.h + gap * 2.0,
            7.0 * scale,
            1.6 * scale,
            ring,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTER: u32 = 0xff0d;
    const TAB: u32 = 0xff09;

    #[test]
    fn enter_alone_never_does_what_cannot_be_undone() {
        let mut focus = ModalFocus::initial(true);
        assert_eq!(focus.handle_keysym(ENTER), ModalKey::Cancel);
        assert_eq!(focus.handle_keysym(TAB), ModalKey::Moved);
        assert_eq!(focus.handle_keysym(ENTER), ModalKey::Confirm);

        let mut focus = ModalFocus::initial(false);
        assert_eq!(focus.handle_keysym(ENTER), ModalKey::Confirm);
    }

    #[test]
    fn arrows_go_to_the_button_on_that_side() {
        let mut focus = ModalFocus::Cancel;
        assert_eq!(focus.handle_keysym(0xff51), ModalKey::Ignored);
        assert_eq!(focus.handle_keysym(0xff53), ModalKey::Moved);
        assert_eq!(focus, ModalFocus::Confirm);
        assert_eq!(focus.handle_keysym(0xff51), ModalKey::Moved);
        assert_eq!(focus, ModalFocus::Cancel);
        // Escape cancels wherever the focus is, other keys do nothing.
        focus = ModalFocus::Confirm;
        assert_eq!(focus.handle_keysym(0xff1b), ModalKey::Cancel);
        assert_eq!(focus.handle_keysym('q' as u32), ModalKey::Ignored);
    }
}
