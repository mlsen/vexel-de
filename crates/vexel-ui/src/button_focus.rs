//! Keyboard focus for the buttons of a page: Tab moves a ring from one to the next, Enter and
//! Space press the one that has it.
//!
//! ```ignore
//! // in the key handler, with the buttons that can be pressed now in reading order:
//! Keysym::Tab => self.focus.step(&buttons, self.modifiers.shift),
//! Keysym::Return | Keysym::space => self.press(self.focus.target().cloned()),
//! // after drawing the button `focus.target()`:
//! draw_focus_ring(canvas, rect, scale, theme);
//! ```

use vexel_protocol::Theme;

use crate::{Canvas, Color, UiRect};

/// Which of the buttons `T` has the keyboard.
#[derive(Debug, Clone)]
pub struct ButtonFocus<T> {
    /// The button and its place in the order of the page, to go on from there if it is gone.
    at: Option<(T, usize)>,
    /// Reached with the keyboard. A button that was clicked only marks where Tab goes on.
    visible: bool,
}

impl<T> Default for ButtonFocus<T> {
    fn default() -> Self {
        Self {
            at: None,
            visible: false,
        }
    }
}

impl<T: Clone + PartialEq> ButtonFocus<T> {
    /// The button with the ring. It may be switched off at the moment: then it is not drawn
    /// and must not be pressed.
    pub fn target(&self) -> Option<&T> {
        self.at.as_ref().filter(|_| self.visible).map(|(b, _)| b)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// `button` was clicked: Tab goes on from there. Clicks elsewhere change nothing.
    pub fn clicked(&mut self, order: &[T], button: &T) {
        if let Some(i) = order.iter().position(|b| b == button) {
            self.at = Some((button.clone(), i));
            self.visible = false;
        }
    }

    /// Tab, or Shift+Tab with `back`, among the buttons in `order`. Returns the new one.
    pub fn step(&mut self, order: &[T], back: bool) -> Option<&T> {
        let len = order.len();
        if len == 0 {
            return None;
        }
        let next = match &self.at {
            Some((button, was)) => match (order.iter().position(|b| b == button), back) {
                (Some(i), false) => (i + 1) % len,
                (Some(i), true) => (i + len - 1) % len,
                // Gone: the one that took its place is next.
                (None, false) => was % len,
                (None, true) => (was.min(&len) + len - 1) % len,
            },
            None if back => len - 1,
            None => 0,
        };
        self.at = Some((order[next].clone(), next));
        self.visible = true;
        self.target()
    }
}

/// Draws the ring that marks the control at `r` as the one with the keyboard.
pub fn draw_focus_ring(canvas: &mut Canvas, r: UiRect, scale: f32, theme: &Theme) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_walks_through_the_buttons_in_both_directions() {
        let order = ["check", "update", "clean"];
        let mut focus = ButtonFocus::default();
        assert_eq!(focus.target(), None);
        assert_eq!(focus.step(&order, false), Some(&"check"));
        assert_eq!(focus.step(&order, false), Some(&"update"));
        assert_eq!(focus.step(&order, true), Some(&"check"));
        assert_eq!(focus.step(&order, true), Some(&"clean"));
        assert_eq!(focus.step(&order, false), Some(&"check"));
        focus.clear();
        assert_eq!(focus.step(&order, true), Some(&"clean"));
        assert_eq!(focus.step(&[], false), None);
        assert_eq!(focus.target(), Some(&"clean"));
    }

    #[test]
    fn tab_goes_on_where_a_button_was_or_was_clicked() {
        let mut focus = ButtonFocus::default();
        focus.clicked(&["check", "update", "clean"], &"update");
        assert_eq!(focus.target(), None, "a click shows no ring");
        focus.clicked(&["check", "update", "clean"], &"elsewhere");
        // "update" is gone by now.
        let mut back = focus.clone();
        assert_eq!(focus.step(&["check", "clean"], false), Some(&"clean"));
        assert_eq!(back.step(&["check", "clean"], true), Some(&"check"));
    }
}
