//! Keyboard and pointer handling of PDF mode.

use smithay_client_toolkit::seat::{
    keyboard::{KeyEvent, Keysym},
    pointer::{PointerEvent, PointerEventKind},
};
use vexel_ui::{InputKey, TextInputEvent};

use crate::pdf_ui::PdfHit;
use crate::pdf_view::{Fit, PdfView};
use crate::{ViewApp, BTN_LEFT};

/// Arrow-key scroll step in logical pixels.
const LINE_STEP: f64 = 56.0;
/// Wheel notch in logical pixels.
const WHEEL_STEP: f64 = 52.0;

/// What a key asks of the window around the document.
enum AppAction {
    None,
    Close,
    Fullscreen,
    /// Esc with nothing to close inside the document view.
    Escape,
    /// The key went into the search field and repeats while held.
    RepeatText,
}

/// Keys that keep firing while held (driven by `ViewApp::process_key_repeat`).
pub fn is_repeatable(sym: Keysym) -> bool {
    matches!(
        sym,
        Keysym::Up
            | Keysym::Down
            | Keysym::Left
            | Keysym::Right
            | Keysym::Page_Up
            | Keysym::Page_Down
            | Keysym::space
            | Keysym::plus
            | Keysym::equal
            | Keysym::KP_Add
            | Keysym::minus
            | Keysym::KP_Subtract
    )
}

/// Feeds a key press or repeat into the focused search field. Returns whether the key
/// should repeat while it is held.
fn type_in_search(
    pdf: &mut PdfView,
    sym: Keysym,
    utf8: Option<&str>,
    ctrl: bool,
    shift: bool,
    alt: bool,
) -> bool {
    let Some(search) = pdf.search.as_mut().filter(|s| s.input.focused) else {
        return false;
    };
    let event = search
        .input
        .handle_keysym(sym.raw(), utf8, ctrl, shift, alt);
    if event == TextInputEvent::Changed {
        pdf.search_changed();
    }
    InputKey::from_keysym(sym.raw(), utf8).repeats_in_text(ctrl, alt)
}

/// Scrolling, paging and zoom keys. Returns `false` when `sym` is not one of them.
pub fn nav_key(pdf: &mut PdfView, sym: Keysym, shift: bool) -> bool {
    let bs = pdf.buf_scale;
    let line = LINE_STEP * bs;
    let page_h = pdf.rects.viewport.h as f64 * 0.9;
    match sym {
        Keysym::Down => pdf.scroll_by(0.0, line),
        Keysym::Up => pdf.scroll_by(0.0, -line),
        Keysym::Left | Keysym::Right => {
            let dir = if sym == Keysym::Left { -1.0 } else { 1.0 };
            if pdf.doc_wider_than_viewport() {
                pdf.scroll_by(dir * line, 0.0);
            } else if dir < 0.0 {
                pdf.prev_page();
            } else {
                pdf.next_page();
            }
        }
        Keysym::Page_Down => pdf.next_page(),
        Keysym::Page_Up => pdf.prev_page(),
        Keysym::space => pdf.scroll_by(0.0, if shift { -page_h } else { page_h }),
        Keysym::plus | Keysym::equal | Keysym::KP_Add => pdf.zoom_centered(1.2),
        Keysym::minus | Keysym::KP_Subtract => pdf.zoom_centered(1.0 / 1.2),
        _ => return false,
    }
    true
}

fn press_key(pdf: &mut PdfView, event: &KeyEvent, ctrl: bool, shift: bool, alt: bool) -> AppAction {
    let sym = event.keysym;
    let utf8 = event.utf8.as_deref();
    let search_focused = pdf.search.as_ref().is_some_and(|s| s.input.focused);

    if ctrl && matches!(sym, Keysym::q | Keysym::Q | Keysym::w | Keysym::W) {
        return AppAction::Close;
    }
    if ctrl && matches!(sym, Keysym::f | Keysym::F) {
        pdf.open_search();
        return AppAction::None;
    }
    if matches!(sym, Keysym::F3) {
        pdf.search_step(!shift);
        return AppAction::None;
    }

    if search_focused {
        match sym {
            Keysym::Escape => pdf.close_search(),
            Keysym::Return | Keysym::KP_Enter => pdf.search_step(!shift),
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                nav_key(pdf, sym, shift);
            }
            _ => {
                if type_in_search(pdf, sym, utf8, ctrl, shift, alt) {
                    return AppAction::RepeatText;
                }
            }
        }
        return AppAction::None;
    }

    if !ctrl && nav_key(pdf, sym, shift) {
        return AppAction::None;
    }
    match sym {
        Keysym::plus | Keysym::equal | Keysym::KP_Add => pdf.zoom_centered(1.2),
        Keysym::minus | Keysym::KP_Subtract => pdf.zoom_centered(1.0 / 1.2),
        Keysym::Home => pdf.first_page(),
        Keysym::End => pdf.last_page(),
        Keysym::w | Keysym::W => pdf.set_fit(Fit::Width),
        Keysym::f | Keysym::F | Keysym::_0 | Keysym::KP_0 => pdf.set_fit(Fit::Page),
        Keysym::_1 | Keysym::KP_1 => pdf.set_zoom(1.0),
        Keysym::F9 => pdf.toggle_sidebar(),
        Keysym::F11 => return AppAction::Fullscreen,
        Keysym::slash => pdf.open_search(),
        Keysym::Escape => {
            if pdf.search.is_some() {
                pdf.close_search();
            } else {
                return AppAction::Escape;
            }
        }
        _ => {}
    }
    AppAction::None
}

impl ViewApp {
    pub(crate) fn pdf_press_key(&mut self, event: &KeyEvent) {
        let (ctrl, shift, alt) = (
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        );
        let Some(pdf) = self.pdf.as_mut() else {
            return;
        };
        let search_focused = pdf.search.as_ref().is_some_and(|s| s.input.focused);
        self.key_repeater.clear();
        let action = press_key(pdf, event, ctrl, shift, alt);
        self.dirty = true;
        match action {
            AppAction::None => {}
            AppAction::Close => self.request_close_window(),
            AppAction::Fullscreen => self.toggle_fullscreen(),
            AppAction::Escape => {
                if self.fullscreen {
                    self.toggle_fullscreen();
                } else {
                    self.request_close_window();
                }
            }
            AppAction::RepeatText => {
                self.key_repeater
                    .on_press((event.raw_code, event.keysym, event.utf8.clone()));
            }
        }
        let typing = search_focused
            && !matches!(
                event.keysym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            );
        if is_repeatable(event.keysym) && !ctrl && !typing {
            let now = std::time::Instant::now();
            self.held_nav = Some((
                event.keysym,
                now + std::time::Duration::from_millis(200),
                now,
            ));
        }
    }

    /// Repeats a key held in the search field.
    pub(crate) fn repeat_search_key(&mut self) {
        let Some((_, sym, utf8)) = self.key_repeater.poll() else {
            return;
        };
        let m = self.modifiers;
        let typed = self
            .pdf
            .as_mut()
            .is_some_and(|pdf| type_in_search(pdf, sym, utf8.as_deref(), m.ctrl, m.shift, m.alt));
        if typed {
            self.dirty = true;
        } else {
            self.key_repeater.clear();
        }
    }

    fn pdf_hit(&mut self, hit: PdfHit) {
        let Some(pdf) = self.pdf.as_mut() else {
            return;
        };
        match hit {
            PdfHit::PrevPage => pdf.prev_page(),
            PdfHit::NextPage => pdf.next_page(),
            PdfHit::ZoomIn => pdf.zoom_centered(1.2),
            PdfHit::ZoomOut => pdf.zoom_centered(1.0 / 1.2),
            PdfHit::Zoom100 => pdf.set_zoom(1.0),
            PdfHit::FitWidth => pdf.set_fit(Fit::Width),
            PdfHit::FitPage => pdf.set_fit(Fit::Page),
            PdfHit::ToggleSidebar => pdf.toggle_sidebar(),
            PdfHit::ToggleSearch => {
                if pdf.search.is_some() {
                    pdf.close_search();
                } else {
                    pdf.open_search();
                }
            }
            PdfHit::SearchPrev => pdf.search_step(false),
            PdfHit::SearchNext => pdf.search_step(true),
            PdfHit::SearchClose => pdf.close_search(),
        }
        self.pdf_renderer.hovered = None;
        self.dirty = true;
    }

    pub(crate) fn pdf_pointer_event(&mut self, event: &PointerEvent) {
        let bs = self.scale.factor();
        let (lx, ly) = event.position;
        let (px, py) = (lx * bs, ly * bs);
        match event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.pointer_pos = event.position;
                if self.dragging {
                    let dx = (lx - self.drag_last_pos.0) * bs;
                    let dy = (ly - self.drag_last_pos.1) * bs;
                    self.drag_last_pos = event.position;
                    if let Some(pdf) = self.pdf.as_mut() {
                        pdf.scroll_by(-dx, -dy);
                        self.dirty = true;
                    }
                } else {
                    let next = self.pdf_renderer.hit_test(lx, ly);
                    if next != self.pdf_renderer.hovered {
                        self.pdf_renderer.hovered = next;
                        self.dirty = true;
                    }
                }
            }
            PointerEventKind::Leave { .. } => {
                self.dragging = false;
                if self.pdf_renderer.hovered.take().is_some() {
                    self.dirty = true;
                }
            }
            PointerEventKind::Press {
                button: BTN_LEFT, ..
            } => {
                if let Some(hit) = self.pdf_renderer.hit_test(lx, ly) {
                    self.pdf_hit(hit);
                    return;
                }
                let (pxf, pyf) = (px as f32, py as f32);
                let clear_hit = self
                    .pdf_renderer
                    .search_clear
                    .is_some_and(|r| r.contains(pxf, pyf));
                let box_hit = self
                    .pdf_renderer
                    .search_box
                    .is_some_and(|r| r.contains(pxf, pyf));
                let Some(pdf) = self.pdf.as_mut() else {
                    return;
                };
                self.dirty = true;
                if let Some(search) = pdf.search.as_mut() {
                    search.input.focused = box_hit;
                    if clear_hit {
                        search.input.clear();
                        pdf.search_changed();
                        return;
                    }
                    if box_hit {
                        return;
                    }
                }
                if let Some(side) = pdf.rects.sidebar.filter(|r| r.contains(px, py)) {
                    if let Some(page) = pdf.thumb_at(py - side.y as f64) {
                        pdf.goto_page(page);
                    }
                } else if pdf.rects.viewport.contains(px, py) {
                    self.dragging = true;
                    self.drag_last_pos = event.position;
                }
            }
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            } => {
                self.dragging = false;
            }
            PointerEventKind::Axis {
                horizontal,
                vertical,
                ..
            } => {
                let ctrl = self.modifiers.ctrl;
                let shift = self.modifiers.shift;
                let Some(pdf) = self.pdf.as_mut() else {
                    return;
                };
                let amount = |discrete: i32, absolute: f64| {
                    if discrete != 0 {
                        discrete as f64 * WHEEL_STEP * bs
                    } else {
                        absolute * 1.5 * bs
                    }
                };
                if ctrl {
                    let dir = if vertical.discrete != 0 {
                        -vertical.discrete as f64
                    } else {
                        -(vertical.absolute / 15.0).clamp(-3.0, 3.0)
                    };
                    if dir.abs() > 0.001 {
                        let vp = pdf.rects.viewport;
                        let ax = (px - vp.x as f64).clamp(0.0, vp.w as f64);
                        let ay = (py - vp.y as f64).clamp(0.0, vp.h as f64);
                        pdf.zoom_at(1.15_f64.powf(dir), ax, ay);
                    }
                } else {
                    let mut dx = amount(horizontal.discrete, horizontal.absolute);
                    let mut dy = amount(vertical.discrete, vertical.absolute);
                    if shift && dx == 0.0 {
                        std::mem::swap(&mut dx, &mut dy);
                    }
                    match pdf.rects.sidebar.filter(|r| r.contains(px, py)) {
                        Some(_) => pdf.scroll_sidebar(dy),
                        None => pdf.scroll_by(dx, dy),
                    }
                }
                self.dirty = true;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_repeat_in_the_search_field_only() {
        let mut pdf = PdfView::open("/nonexistent/a.pdf".into(), std::sync::Arc::new(|| {}));
        let press = |pdf: &mut PdfView, sym, utf8| {
            let event = KeyEvent {
                time: 0,
                raw_code: 30,
                keysym: sym,
                utf8: Option::map(utf8, str::to_string),
            };
            matches!(
                press_key(pdf, &event, false, false, false),
                AppAction::RepeatText
            )
        };
        assert!(!press(&mut pdf, Keysym::BackSpace, None));
        pdf.open_search();
        assert!(press(&mut pdf, Keysym::a, Some("a")));
        for _ in 0..3 {
            assert!(type_in_search(
                &mut pdf,
                Keysym::a,
                Some("a"),
                false,
                false,
                false
            ));
        }
        assert_eq!(pdf.search.as_ref().unwrap().input.text(), "aaaa");
        assert!(press(&mut pdf, Keysym::BackSpace, None));
        assert!(type_in_search(
            &mut pdf,
            Keysym::BackSpace,
            None,
            false,
            false,
            false
        ));
        assert_eq!(pdf.search.as_ref().unwrap().input.text(), "aa");
        // Enter jumps once, and a field that lost the focus takes nothing more.
        assert!(!press(&mut pdf, Keysym::Return, None));
        pdf.search.as_mut().unwrap().input.focused = false;
        assert!(!type_in_search(
            &mut pdf,
            Keysym::a,
            Some("a"),
            false,
            false,
            false
        ));
        assert_eq!(pdf.search.as_ref().unwrap().input.text(), "aa");
    }
}
