//! Using the pages without a mouse: Tab moves a ring from control to control, Enter or Space
//! does what a click does, Left and Right move a slider.

use std::mem::discriminant;

use smithay_client_toolkit::seat::keyboard::Keysym;
use vexel_ui::{Canvas, Color};

use crate::fields::TextField;
use crate::pages_users::UserField;
use crate::ui::{HitRect, SettingsHit, SettingsPage, SettingsRenderer};
use crate::SettingsApp;

/// The control that has the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    pub hit: SettingsHit,
    /// Its place in the order of the page, to go on from there if it is gone.
    pub index: usize,
    /// Reached with the keyboard. A control that was clicked only marks where Tab goes on.
    pub visible: bool,
}

impl Focus {
    pub fn new(hit: SettingsHit) -> Self {
        Self {
            hit,
            index: 0,
            visible: true,
        }
    }

    /// Where the control is in `order` now. Some hits carry the state they change; such a
    /// control is still the same one if its place is.
    fn position(&self, order: &[&HitRect]) -> Option<usize> {
        order.iter().position(|t| t.hit == self.hit).or_else(|| {
            let same_place = order.get(self.index)?;
            (discriminant(&same_place.hit) == discriminant(&self.hit)).then_some(self.index)
        })
    }

    /// The place Tab goes to from here among `len` controls.
    fn next(&self, at: Option<usize>, len: usize, back: bool) -> usize {
        match (at, back) {
            (Some(i), false) => (i + 1) % len,
            (Some(i), true) => (i + len - 1) % len,
            // Gone: the one that took its place is next.
            (None, false) => self.index % len,
            (None, true) => (self.index.min(len) + len - 1) % len,
        }
    }
}

fn takes_focus(hit: &SettingsHit) -> bool {
    match hit {
        // Emptying a field is done in the field.
        SettingsHit::FieldButton(field) => matches!(
            field,
            TextField::WifiPassword
                | TextField::User(UserField::Password)
                | TextField::User(UserField::Confirm)
        ),
        // Has the keyboard for as long as it is shown.
        SettingsHit::BtPairInput => false,
        _ => true,
    }
}

/// The controls among `targets` in reading order: row by row, each from left to right.
fn reading_order(targets: &[HitRect]) -> Vec<&HitRect> {
    let mut rest: Vec<&HitRect> = Vec::with_capacity(targets.len());
    for t in targets.iter().filter(|t| takes_focus(&t.hit)) {
        if !rest.iter().any(|seen| seen.hit == t.hit) {
            rest.push(t);
        }
    }
    let center = |t: &HitRect| t.y + t.h * 0.5;
    rest.sort_by(|a, b| center(a).total_cmp(&center(b)));
    let mut start = 0;
    while start < rest.len() {
        let bottom = rest[start].y + rest[start].h;
        let len = rest[start..]
            .iter()
            .take_while(|t| center(t) < bottom)
            .count()
            .max(1);
        rest[start..start + len].sort_by(|a, b| a.x.total_cmp(&b.x));
        start += len;
    }
    rest
}

impl SettingsRenderer {
    /// What Tab walks through: the controls of the page, then the save button.
    fn focus_order(&self) -> Vec<&HitRect> {
        let mut order = reading_order(&self.targets);
        order.extend(
            self.hits
                .iter()
                .find(|h| h.hit == SettingsHit::SaveAndApply),
        );
        order
    }

    /// Brings `focus` in line with what was just drawn.
    pub(crate) fn refresh_focus(&self, focus: &mut Option<Focus>) {
        let Some(focus) = focus.as_mut() else {
            return;
        };
        let order = self.focus_order();
        match focus.position(&order) {
            Some(i) => {
                focus.hit = order[i].hit.clone();
                focus.index = i;
            }
            None => focus.visible = false,
        }
    }

    /// `hit` was clicked: Tab goes on from there. Clicks outside the page change nothing.
    pub(crate) fn click_focus(&self, focus: &mut Option<Focus>, hit: &SettingsHit) {
        if let Some(index) = self.focus_order().iter().position(|t| &t.hit == hit) {
            *focus = Some(Focus {
                hit: hit.clone(),
                index,
                visible: false,
            });
        }
    }

    /// Draws the ring around the control with the keyboard if it is one of `rects`. A text
    /// field shows by itself that it has the keyboard.
    pub(crate) fn draw_focus_ring(
        &self,
        canvas: &mut Canvas,
        focus: Option<&Focus>,
        rects: &[&HitRect],
        accent: Color,
    ) {
        let Some(focus) = focus.filter(|f| f.visible) else {
            return;
        };
        let Some(t) = focus.position(rects).map(|i| rects[i]) else {
            return;
        };
        if matches!(t.hit, SettingsHit::FocusField(_)) {
            return;
        }
        let s = self.layout_scale;
        let gap = 2.0 * s;
        canvas.stroke_rounded_rect(
            t.x - gap,
            t.y - gap,
            t.w + gap * 2.0,
            t.h + gap * 2.0,
            6.0 * s,
            1.8 * s,
            accent,
        );
    }

    /// What Enter does in the open dropdown with entry `sel` marked. `None` if the list drawn
    /// last is not the one for `typed`: its entries have other places.
    fn dropdown_choice(&self, sel: Option<usize>, typed: &str) -> Option<SettingsHit> {
        if self.dropdown_items_for != typed {
            return None;
        }
        let marked = sel.and_then(|i| self.dropdown_items.get(i));
        Some(marked.map_or(SettingsHit::CloseDropdown, |(hit, _)| hit.clone()))
    }

    pub(crate) fn draw_page_focus(
        &self,
        canvas: &mut Canvas,
        focus: Option<&Focus>,
        accent: Color,
    ) {
        if focus.is_some_and(|f| f.visible) {
            self.draw_focus_ring(canvas, focus, &reading_order(&self.targets), accent);
        }
    }

    pub(crate) fn draw_footer_focus(
        &self,
        canvas: &mut Canvas,
        focus: Option<&Focus>,
        accent: Color,
    ) {
        if focus.is_some_and(|f| f.hit == SettingsHit::SaveAndApply) {
            let save = self
                .hits
                .iter()
                .find(|h| h.hit == SettingsHit::SaveAndApply);
            self.draw_focus_ring(canvas, focus, save.as_slice(), accent);
        }
    }
}

/// `value` moved by `by` on a slider from `lo` to `hi`. A value set elsewhere can lie outside
/// the slider: it moves towards it, never past it in the other direction.
fn stepped(value: i32, by: i32, lo: i32, hi: i32) -> i32 {
    (value + by).clamp(lo.min(value), hi.max(value))
}

impl SettingsApp {
    /// Gives `hit` the keyboard and scrolls it into view.
    fn set_focus(&mut self, hit: SettingsHit, index: usize) {
        self.search_input.focused = false;
        self.focused_field = match hit {
            SettingsHit::FocusField(field) => Some(field),
            _ => None,
        };
        self.reveal = Some(hit.clone());
        self.focus = Some(Focus {
            index,
            ..Focus::new(hit)
        });
        self.mark_dirty();
    }

    /// Tab, or Shift+Tab with `back`.
    pub(crate) fn move_focus(&mut self, back: bool) {
        let order = self.renderer.focus_order();
        if order.is_empty() {
            return;
        }
        let at = self.focus.as_ref().and_then(|f| f.position(&order));
        let next = match &self.focus {
            Some(focus) => focus.next(at, order.len(), back),
            None if back => order.len() - 1,
            None => 0,
        };
        let mut target = order[next].hit.clone();
        // The table of shortcuts only draws the rows in view: go on to the hidden ones.
        if let (SettingsPage::Keybinds, Some(at)) = (self.page, at) {
            match (&order[at].hit, &target) {
                (SettingsHit::DeleteRow(_), SettingsHit::RecaptureRow(_)) => {}
                (&SettingsHit::DeleteRow(row), _)
                    if !back && row + 1 < self.config.keybinds.len() =>
                {
                    self.kb_scroll += 1;
                    target = SettingsHit::RecaptureRow(row + 1);
                }
                (&SettingsHit::RecaptureRow(row), _)
                    if back && row > 0 && row == self.kb_scroll =>
                {
                    self.kb_scroll -= 1;
                    target = SettingsHit::DeleteRow(row - 1);
                }
                _ => {}
            }
        }
        self.set_focus(target, next);
    }

    /// A key press outside text fields and dialogs. Returns whether it was one for the
    /// control with the keyboard.
    pub(crate) fn press_on_focus(&mut self, sym: Keysym) -> bool {
        if matches!(sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            self.move_focus(self.modifiers.shift || sym == Keysym::ISO_Left_Tab);
            return true;
        }
        let Some(focus) = self.focus.clone().filter(|f| f.visible) else {
            return false;
        };
        match sym {
            Keysym::Escape => {
                self.focus = None;
                self.mark_dirty();
                true
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                let drawn = self.renderer.focus_order();
                let Some(t) = drawn.iter().find(|t| t.hit == focus.hit) else {
                    return true;
                };
                let px = t.x + t.w * 0.5;
                // A click on a slider sets it to the place clicked.
                if !is_slider(&focus.hit) {
                    self.handle_click(focus.hit, px);
                }
                true
            }
            Keysym::Left | Keysym::Right if is_slider(&focus.hit) => {
                self.step_slider(&focus.hit, if sym == Keysym::Right { 1 } else { -1 });
                true
            }
            _ => false,
        }
    }

    fn step_slider(&mut self, slider: &SettingsHit, step: i32) {
        match slider {
            SettingsHit::VolumeSlider => {
                let pct = i32::from(self.audio_net.volume_pct);
                self.set_volume(stepped(pct, step * 5, 0, 100) as u8);
            }
            SettingsHit::ScaleSlider => {
                let scale = self
                    .config
                    .ui_scale
                    .unwrap_or(self.theme.typography.ui_scale);
                let pct = (scale * 20.0).round() as i32 * 5;
                self.apply_global_scale(stepped(pct, step * 5, 100, 200) as f32 / 100.0);
                self.save_and_apply();
            }
            SettingsHit::NightLightSlider => {
                let k = self.config.night_light_temp_k as i32;
                self.set_night_light_temp(stepped(k, step * 250, 2500, 6500) as u32);
                self.save_and_apply();
            }
            SettingsHit::AccelSlider => {
                self.handle_click(SettingsHit::StepAccelSpeed(step * 10), 0.0);
            }
            _ => {}
        }
    }

    /// Up or Down in the open dropdown.
    pub(crate) fn step_dropdown(&mut self, step: isize) {
        let items = &self.renderer.dropdown_items;
        if items.is_empty() {
            return;
        }
        let next = match self.dropdown_sel {
            Some(i) => (i as isize + step).clamp(0, items.len() as isize - 1) as usize,
            None => items.iter().position(|(_, chosen)| *chosen).unwrap_or(0),
        };
        self.dropdown_sel = Some(next);
        self.dropdown_scroll = scroll_to_row(next, self.dropdown_scroll);
        self.mark_dirty();
    }

    /// Enter in the open dropdown: takes the marked entry, or closes the list without one.
    pub(crate) fn accept_dropdown(&mut self) {
        let typed = self.dropdown_filter.text();
        match self.renderer.dropdown_choice(self.dropdown_sel, typed) {
            Some(hit) => self.handle_click(hit, 0.0),
            None => self.accept_when_drawn = true,
        }
    }

    /// Enter was pressed before the list for the typed text was on screen: now it is.
    pub(crate) fn accept_drawn_dropdown(&mut self) {
        if std::mem::take(&mut self.accept_when_drawn) && self.open_dropdown.is_some() {
            self.accept_dropdown();
        }
    }
}

fn is_slider(hit: &SettingsHit) -> bool {
    matches!(
        hit,
        SettingsHit::VolumeSlider
            | SettingsHit::ScaleSlider
            | SettingsHit::NightLightSlider
            | SettingsHit::AccelSlider
    )
}

/// Height of a dropdown entry in layout units, and how many are shown at once.
pub const DROPDOWN_ROW_H: f32 = 28.0;
pub const DROPDOWN_ROWS: usize = 8;

/// The dropdown's scroll offset, changed as little as needed to show `row`.
fn scroll_to_row(row: usize, offset: f32) -> f32 {
    let top = row as f32 * DROPDOWN_ROW_H;
    let highest = top - (DROPDOWN_ROWS - 1) as f32 * DROPDOWN_ROW_H;
    offset.clamp(highest.max(0.0), top)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(x: f32, y: f32, w: f32, h: f32, hit: SettingsHit) -> HitRect {
        HitRect { x, y, w, h, hit }
    }

    #[test]
    fn tab_goes_row_by_row_whatever_the_order_of_drawing() {
        let targets = [
            // A row draws its buttons from right to left, and they differ in height.
            target(300.0, 100.0, 28.0, 26.0, SettingsHit::DeleteRow(0)),
            target(100.0, 98.0, 80.0, 30.0, SettingsHit::RecaptureRow(0)),
            target(300.0, 140.0, 28.0, 26.0, SettingsHit::DeleteRow(1)),
            target(300.0, 10.0, 80.0, 28.0, SettingsHit::NetRescan),
            // Two targets of one control count once.
            target(300.0, 142.0, 28.0, 26.0, SettingsHit::DeleteRow(1)),
            target(0.0, 200.0, 90.0, 26.0, SettingsHit::BtPairInput),
        ];
        let order: Vec<_> = reading_order(&targets).iter().map(|t| &t.hit).collect();
        assert_eq!(
            order,
            [
                &SettingsHit::NetRescan,
                &SettingsHit::RecaptureRow(0),
                &SettingsHit::DeleteRow(0),
                &SettingsHit::DeleteRow(1),
            ]
        );
    }

    #[test]
    fn focus_stays_on_a_control_whose_hit_carries_its_state() {
        let connect = |active| SettingsHit::NetToggleConn("u1".into(), active);
        let targets = [
            target(0.0, 0.0, 10.0, 10.0, SettingsHit::NetRescan),
            target(0.0, 20.0, 10.0, 10.0, connect(true)),
        ];
        let order = reading_order(&targets);
        let mut focus = Focus {
            index: 1,
            ..Focus::new(connect(false))
        };
        assert_eq!(focus.position(&order), Some(1));
        // Gone altogether: nothing has the focus, and Tab goes to what is in its place.
        focus.hit = SettingsHit::NetPwSubmit;
        assert_eq!(focus.position(&order), None);
        assert_eq!(focus.next(None, 2, false), 1);
        assert_eq!(focus.next(None, 2, true), 0);
        assert_eq!(focus.next(Some(1), 2, false), 0);
        assert_eq!(focus.next(Some(0), 2, true), 1);
    }

    #[test]
    fn a_slider_step_never_goes_the_other_way() {
        assert_eq!(stepped(150, 5, 100, 200), 155);
        assert_eq!(stepped(200, 5, 100, 200), 200);
        // A scale of 250 % or 90 % set outside the slider.
        assert_eq!(stepped(250, 5, 100, 200), 250);
        assert_eq!(stepped(250, -5, 100, 200), 245);
        assert_eq!(stepped(90, -5, 100, 200), 90);
        assert_eq!(stepped(90, 5, 100, 200), 95);
    }

    #[test]
    fn enter_never_takes_an_entry_of_the_list_before_the_last_letter() {
        let mut renderer = SettingsRenderer::new();
        let all = [SettingsHit::NetRescan, SettingsHit::BtScan];
        renderer.dropdown_items = all.map(|hit| (hit, false)).to_vec();
        assert_eq!(
            renderer.dropdown_choice(Some(1), ""),
            Some(SettingsHit::BtScan)
        );
        assert_eq!(
            renderer.dropdown_choice(None, ""),
            Some(SettingsHit::CloseDropdown)
        );
        // "b" was typed, but the list on screen is still the full one.
        assert_eq!(renderer.dropdown_choice(Some(0), "b"), None);
        renderer.dropdown_items.remove(0);
        renderer.dropdown_items_for = "b".into();
        assert_eq!(
            renderer.dropdown_choice(Some(0), "b"),
            Some(SettingsHit::BtScan)
        );
    }

    #[test]
    fn the_marked_dropdown_entry_is_scrolled_into_view() {
        assert_eq!(scroll_to_row(3, 0.0), 0.0);
        assert_eq!(scroll_to_row(8, 0.0), DROPDOWN_ROW_H);
        assert_eq!(scroll_to_row(2, 200.0), 2.0 * DROPDOWN_ROW_H);
    }
}
