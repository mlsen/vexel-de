use vexel_protocol::Theme;

use crate::canvas::Canvas;
use crate::color::Color;
use crate::text::{TextAlign, TextEngine, TextStyle};
use crate::widgets::{ScrollbarHit, ScrollbarMetrics, UiRect};

/// Declarative row entry displayed inside [`SettingsModalState::render`].
#[derive(Debug, Clone)]
pub enum SettingRow {
    Section {
        title: String,
    },
    Toggle {
        id: u16,
        label: String,
        desc: Option<String>,
        value: bool,
    },
    Choice {
        id: u16,
        label: String,
        desc: Option<String>,
        /// `(option_value, display_label)`
        options: Vec<(String, String)>,
        selected: String,
    },
    Stepper {
        id: u16,
        label: String,
        desc: Option<String>,
        display: String,
        can_dec: bool,
        can_inc: bool,
    },
}

/// Interactive hit target emitted by [`SettingsModalState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsModalHit {
    Close,
    Reset,
    Toggle(u16),
    Choice(u16, String),
    Step(u16, i32),
}

/// Reusable state, scrolling, hit-testing, and rendering for a native VEXEL in-app settings modal
/// (`Ctrl+,`).
#[derive(Debug, Default)]
pub struct SettingsModalState {
    pub open: bool,
    pub scroll: f32,
    pub max_scroll: f32,
    pub hovered: Option<SettingsModalHit>,
    hovered_idx: Option<usize>,
    pub card_rect: UiRect,
    hits: Vec<(UiRect, SettingsModalHit)>,
    scrollbar: Option<ScrollbarMetrics>,
    hovered_scrollbar: bool,
    dragging_scrollbar: Option<f32>,
}

impl SettingsModalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&mut self) {
        self.open = true;
        self.scroll = 0.0;
        self.hovered = None;
        self.hovered_idx = None;
        self.dragging_scrollbar = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hovered = None;
        self.hovered_idx = None;
        self.hovered_scrollbar = false;
        self.dragging_scrollbar = None;
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    pub fn scroll_by(&mut self, delta_px: f32) -> bool {
        if self.max_scroll <= 0.5 {
            return false;
        }
        let next = (self.scroll + delta_px).clamp(0.0, self.max_scroll);
        if (next - self.scroll).abs() > 0.25 {
            self.scroll = next;
            true
        } else {
            false
        }
    }

    /// Updates hover & scrollbar dragging in physical buffer pixels. Returns `true` if a redraw is needed.
    pub fn on_pointer_motion(&mut self, px: f32, py: f32, scale: f32) -> bool {
        if let Some(grab_off) = self.dragging_scrollbar {
            if let Some(sb) = self.scrollbar {
                let next = sb.offset_for_pointer(py, grab_off) as f32;
                if (next - self.scroll).abs() > 0.5 {
                    self.scroll = next.clamp(0.0, self.max_scroll);
                    return true;
                }
            }
            return false;
        }

        let sb_hov = self
            .scrollbar
            .is_some_and(|sb| sb.hit_test(px, py, 5.0 * scale) != ScrollbarHit::None);
        let (next_idx, next_hov) = if sb_hov {
            (None, None)
        } else {
            self.hit_test_indexed(px, py)
        };
        let changed = sb_hov != self.hovered_scrollbar
            || next_hov != self.hovered
            || next_idx != self.hovered_idx;
        self.hovered_scrollbar = sb_hov;
        self.hovered = next_hov;
        self.hovered_idx = next_idx;
        changed
    }

    /// Handles a left-button press in physical buffer pixels.
    /// Returns `(needs_redraw, optional_action)`.
    pub fn on_pointer_press(&mut self, px: f32, py: f32, scale: f32) -> (bool, Option<SettingsModalHit>) {
        if let Some(sb) = self.scrollbar {
            match sb.hit_test(px, py, 5.0 * scale) {
                ScrollbarHit::Thumb => {
                    self.dragging_scrollbar = Some(py - sb.thumb.y);
                    return (true, None);
                }
                ScrollbarHit::TrackAbove => {
                    let changed = self.scroll_by(-(sb.visible_items as f32 * 0.8));
                    return (changed, None);
                }
                ScrollbarHit::TrackBelow => {
                    let changed = self.scroll_by(sb.visible_items as f32 * 0.8);
                    return (changed, None);
                }
                ScrollbarHit::None => {}
            }
        }

        if let Some(hit) = self.hit_test(px, py) {
            return (true, Some(hit));
        }

        if self.card_rect.w > 0.0 && !self.card_rect.contains(px, py) {
            return (true, Some(SettingsModalHit::Close));
        }

        (false, None)
    }

    pub fn on_pointer_release(&mut self) -> bool {
        self.dragging_scrollbar.take().is_some()
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hovered.is_some() || self.hovered_idx.is_some() || self.hovered_scrollbar;
        self.hovered = None;
        self.hovered_idx = None;
        self.hovered_scrollbar = false;
        changed
    }

    fn hit_test_indexed(&self, px: f32, py: f32) -> (Option<usize>, Option<SettingsModalHit>) {
        for (idx, (rect, hit)) in self.hits.iter().enumerate().rev() {
            if rect.contains(px, py) {
                return (Some(idx), Some(hit.clone()));
            }
        }
        (None, None)
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<SettingsModalHit> {
        self.hit_test_indexed(px, py).1
    }

    /// Renders the centered settings modal card and populates hit targets for the next pointer event.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text_engine: &mut TextEngine,
        win_w: f32,
        win_h: f32,
        scale: f32,
        theme: &Theme,
        title: &str,
        subtitle: &str,
        reset_label: &str,
        done_label: &str,
        rows: &[SettingRow],
    ) {
        self.hits.clear();
        self.scrollbar = None;

        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(44, 50, 66, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_text = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let text_primary =
            Color::from_hex_or(&theme.colors.text_primary, Color::rgba(232, 236, 244, 255));
        let text_secondary =
            Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
        let text_muted =
            Color::from_hex_or(&theme.colors.text_muted, Color::rgba(110, 120, 140, 255));

        // Backdrop scrim
        canvas.fill_rect(0.0, 0.0, win_w, win_h, Color::rgba(0, 0, 0, 145));

        let pad = 18.0 * scale;
        let card_w = (540.0 * scale).min((win_w - 32.0 * scale).max(280.0 * scale));
        let header_h = 56.0 * scale;
        let footer_h = 52.0 * scale;
        let max_card_h = (win_h - 32.0 * scale).max(220.0 * scale);
        let content_x = (win_w - card_w) * 0.5 + pad;
        let sb_w = 6.0 * scale;
        let content_w = (card_w - pad * 2.0 - sb_w - 8.0 * scale).max(160.0 * scale);

        let pill_style = TextStyle {
            font_family: Some(&theme.typography.ui_font),
            monospace: false,
            size: 11.5 * scale,
            bold: false,
            color: text_primary,
            align: TextAlign::Center,
        };

        // Measure total body height first so the card hugs short lists cleanly and scrolls long ones.
        let mut row_heights: Vec<f32> = Vec::with_capacity(rows.len());
        let mut total_body_h = 8.0 * scale;
        for row in rows {
            let rh = measure_row_height(row, text_engine, content_w, scale, pill_style);
            row_heights.push(rh);
            total_body_h += rh;
        }
        total_body_h += 10.0 * scale;

        let card_h = (header_h + total_body_h + footer_h)
            .min(max_card_h)
            .max(180.0 * scale);
        let cx = (win_w - card_w) * 0.5;
        let cy = (win_h - card_h) * 0.5;
        let radius = (theme.geometry.popover_radius as f32 * scale).max(8.0 * scale);
        self.card_rect = UiRect::new(cx, cy, card_w, card_h);

        let body_top = cy + header_h;
        let body_bottom = cy + card_h - footer_h;
        let body_h = (body_bottom - body_top).max(24.0 * scale);
        self.max_scroll = (total_body_h - body_h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        // Card drop shadow & base fill (scaled to theme shadow_strength for light/dark themes)
        let shadow_alpha = (theme.effects.shadow_strength.clamp(0.1, 0.85) * 200.0).round() as u8;
        canvas.fill_rounded_rect(
            cx,
            cy + 5.0 * scale,
            card_w,
            card_h,
            radius,
            Color::rgba(0, 0, 0, shadow_alpha),
        );
        canvas.fill_rounded_rect(cx, cy, card_w, card_h, radius, surface);

        // 1. Scrollable Body Rows (drawn first so header & footer cleanly mask top/bottom overflow)
        let mut y = body_top + 8.0 * scale - self.scroll;
        for (row, &rh) in rows.iter().zip(row_heights.iter()) {
            let row_bottom = y + rh;
            if row_bottom >= body_top - 4.0 * scale && y <= body_bottom + 4.0 * scale {
                draw_setting_row(
                    canvas,
                    text_engine,
                    row,
                    content_x,
                    y,
                    content_w,
                    rh,
                    body_top,
                    body_bottom,
                    scale,
                    theme,
                    bg,
                    border,
                    accent,
                    accent_text,
                    text_primary,
                    text_secondary,
                    text_muted,
                    self.hovered.as_ref(),
                    &mut self.hits,
                );
            }
            y += rh;
        }

        // Scrollbar inside body
        if self.max_scroll > 0.5 {
            let sb_x = cx + card_w - pad * 0.5 - sb_w;
            if let Some(sb) = ScrollbarMetrics::compute(
                sb_x,
                body_top + 4.0 * scale,
                sb_w,
                (body_h - 8.0 * scale).max(16.0 * scale),
                total_body_h.round() as usize,
                body_h.round() as usize,
                self.scroll.round() as usize,
                26.0 * scale,
            ) {
                sb.render(
                    canvas,
                    self.hovered_scrollbar,
                    self.dragging_scrollbar.is_some(),
                    theme,
                );
                self.scrollbar = Some(sb);
            }
        }

        // 2. Solid Header Mask (covers top scroll overflow cleanly)
        canvas.fill_rounded_rect_corners(
            cx,
            cy,
            card_w,
            header_h,
            radius,
            radius,
            0.0,
            0.0,
            surface,
        );
        canvas.fill_rect(cx, body_top - 1.0, card_w, 1.0, border);

        let close_sz = 26.0 * scale;
        let close_rect = UiRect::new(
            cx + card_w - pad - close_sz,
            cy + (header_h - close_sz) * 0.5,
            close_sz,
            close_sz,
        );
        let close_hov = self.hovered == Some(SettingsModalHit::Close)
            && self.hovered_idx == Some(self.hits.len());
        if close_hov {
            canvas.fill_rounded_rect(
                close_rect.x,
                close_rect.y,
                close_rect.w,
                close_rect.h,
                5.0 * scale,
                border,
            );
        }
        text_engine.draw_text(
            canvas,
            "×",
            close_rect.x.round() as i32,
            close_rect.y.round() as i32,
            close_rect.w.round() as i32,
            close_rect.h.round() as i32,
            TextStyle {
                font_family: Some(&theme.typography.ui_font),
                monospace: false,
                size: 16.0 * scale,
                bold: false,
                color: if close_hov { text_primary } else { text_secondary },
                align: TextAlign::Center,
            },
        );
        self.hits.push((close_rect, SettingsModalHit::Close));

        let title_w = (close_rect.x - (cx + pad) - 8.0 * scale).max(80.0 * scale);
        text_engine.draw_text_ellipsized(
            canvas,
            title,
            (cx + pad).round() as i32,
            (cy + 10.0 * scale).round() as i32,
            title_w.round() as i32,
            (20.0 * scale).round() as i32,
            TextStyle {
                font_family: Some(&theme.typography.ui_font),
                monospace: false,
                size: 14.5 * scale,
                bold: true,
                color: text_primary,
                align: TextAlign::Left,
            },
        );
        if !subtitle.is_empty() {
            text_engine.draw_text_ellipsized(
                canvas,
                subtitle,
                (cx + pad).round() as i32,
                (cy + 32.0 * scale).round() as i32,
                title_w.round() as i32,
                (16.0 * scale).round() as i32,
                TextStyle {
                    font_family: Some(&theme.typography.mono_font),
                    monospace: true,
                    size: 10.0 * scale,
                    bold: false,
                    color: text_muted,
                    align: TextAlign::Left,
                },
            );
        }

        // 3. Solid Footer Mask (covers bottom scroll overflow cleanly)
        canvas.fill_rounded_rect_corners(
            cx,
            body_bottom,
            card_w,
            footer_h,
            0.0,
            0.0,
            radius,
            radius,
            surface,
        );
        canvas.fill_rect(cx, body_bottom, card_w, 1.0, border);

        let btn_h = 30.0 * scale;
        let btn_y = body_bottom + (footer_h - btn_h) * 0.5;
        let btn_r = 5.0 * scale;
        let btn_style = TextStyle {
            font_family: Some(&theme.typography.ui_font),
            monospace: false,
            size: 12.0 * scale,
            bold: true,
            color: accent_text,
            align: TextAlign::Center,
        };

        // Reset button (left)
        let reset_w = (text_engine.measure_width(reset_label, btn_style) + 24.0 * scale)
            .clamp(92.0 * scale, card_w * 0.45);
        let reset_rect = UiRect::new(cx + pad, btn_y, reset_w, btn_h);
        let reset_hov = self.hovered == Some(SettingsModalHit::Reset);
        canvas.fill_rounded_rect(
            reset_rect.x,
            reset_rect.y,
            reset_rect.w,
            reset_rect.h,
            btn_r,
            if reset_hov { border } else { bg },
        );
        canvas.stroke_rounded_rect(
            reset_rect.x,
            reset_rect.y,
            reset_rect.w,
            reset_rect.h,
            btn_r,
            1.0 * scale,
            border,
        );
        text_engine.draw_text(
            canvas,
            reset_label,
            reset_rect.x.round() as i32,
            reset_rect.y.round() as i32,
            reset_rect.w.round() as i32,
            reset_rect.h.round() as i32,
            TextStyle {
                color: text_primary,
                bold: false,
                ..btn_style
            },
        );
        self.hits.push((reset_rect, SettingsModalHit::Reset));

        // Done button (right)
        let done_w = (text_engine.measure_width(done_label, btn_style) + 28.0 * scale)
            .clamp(82.0 * scale, card_w * 0.35);
        let done_rect = UiRect::new(cx + card_w - pad - done_w, btn_y, done_w, btn_h);
        let done_hov = self.hovered == Some(SettingsModalHit::Close)
            && self.hovered_idx == Some(self.hits.len());
        canvas.fill_rounded_rect(
            done_rect.x,
            done_rect.y,
            done_rect.w,
            done_rect.h,
            btn_r,
            if done_hov { accent.with_alpha(230) } else { accent },
        );
        text_engine.draw_text(
            canvas,
            done_label,
            done_rect.x.round() as i32,
            done_rect.y.round() as i32,
            done_rect.w.round() as i32,
            done_rect.h.round() as i32,
            btn_style,
        );
        self.hits.push((done_rect, SettingsModalHit::Close));

        // Outer crisp border drawn last on top of header/footer masks
        canvas.stroke_rounded_rect(cx, cy, card_w, card_h, radius, 1.0 * scale, border);
    }
}

fn measure_row_height(
    row: &SettingRow,
    text_engine: &mut TextEngine,
    content_w: f32,
    scale: f32,
    pill_style: TextStyle<'_>,
) -> f32 {
    match row {
        SettingRow::Section { .. } => 28.0 * scale,
        SettingRow::Toggle { desc, .. } | SettingRow::Stepper { desc, .. } => {
            if desc.is_some() {
                50.0 * scale
            } else {
                38.0 * scale
            }
        }
        SettingRow::Choice { desc, options, .. } => {
            let top_h = if desc.is_some() { 38.0 * scale } else { 24.0 * scale };
            let pill_h = 26.0 * scale;
            let gap = 6.0 * scale;
            let mut cur_x = 0.0f32;
            let mut lines = 1usize;
            for (_, label) in options {
                let pw = (text_engine.measure_width(label, pill_style) + 18.0 * scale)
                    .clamp(48.0 * scale, content_w);
                if cur_x > 0.0 && cur_x + pw > content_w {
                    lines += 1;
                    cur_x = pw + gap;
                } else {
                    cur_x += pw + gap;
                }
            }
            top_h + (lines as f32) * (pill_h + gap) + 8.0 * scale
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_setting_row(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    row: &SettingRow,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    clip_top: f32,
    clip_bottom: f32,
    scale: f32,
    theme: &Theme,
    bg: Color,
    border: Color,
    accent: Color,
    accent_text: Color,
    text_primary: Color,
    text_secondary: Color,
    text_muted: Color,
    hovered: Option<&SettingsModalHit>,
    hits: &mut Vec<(UiRect, SettingsModalHit)>,
) {
    let label_style = TextStyle {
        font_family: Some(&theme.typography.ui_font),
        monospace: false,
        size: 12.5 * scale,
        bold: false,
        color: text_primary,
        align: TextAlign::Left,
    };
    let desc_style = TextStyle {
        font_family: Some(&theme.typography.ui_font),
        monospace: false,
        size: 10.5 * scale,
        bold: false,
        color: text_muted,
        align: TextAlign::Left,
    };

    let push_clipped_hit = |hits: &mut Vec<(UiRect, SettingsModalHit)>, rect: UiRect, hit: SettingsModalHit| {
        let y0 = rect.y.max(clip_top);
        let y1 = (rect.y + rect.h).min(clip_bottom);
        if y1 > y0 + 1.0 {
            hits.push((UiRect::new(rect.x, y0, rect.w, y1 - y0), hit));
        }
    };

    match row {
        SettingRow::Section { title } => {
            text_engine.draw_text_ellipsized(
                canvas,
                &title.to_uppercase(),
                x.round() as i32,
                (y + 8.0 * scale).round() as i32,
                w.round() as i32,
                (16.0 * scale).round() as i32,
                TextStyle {
                    font_family: Some(&theme.typography.ui_font),
                    monospace: false,
                    size: 10.0 * scale,
                    bold: true,
                    color: accent,
                    align: TextAlign::Left,
                },
            );
            canvas.fill_rect(x, y + h - 2.0 * scale, w, 1.0, border.with_alpha(140));
        }
        SettingRow::Toggle { id, label, desc, value } => {
            let sw_w = 40.0 * scale;
            let sw_h = 22.0 * scale;
            let sw_x = x + w - sw_w;
            let sw_y = y + (h - sw_h) * 0.5;
            let text_w = (sw_x - x - 12.0 * scale).max(80.0 * scale);

            if let Some(d) = desc {
                text_engine.draw_text_ellipsized(
                    canvas,
                    label,
                    x.round() as i32,
                    (y + 6.0 * scale).round() as i32,
                    text_w.round() as i32,
                    (18.0 * scale).round() as i32,
                    label_style,
                );
                text_engine.draw_text_ellipsized(
                    canvas,
                    d,
                    x.round() as i32,
                    (y + 25.0 * scale).round() as i32,
                    text_w.round() as i32,
                    (16.0 * scale).round() as i32,
                    desc_style,
                );
            } else {
                text_engine.draw_text_ellipsized(
                    canvas,
                    label,
                    x.round() as i32,
                    y.round() as i32,
                    text_w.round() as i32,
                    h.round() as i32,
                    label_style,
                );
            }

            let hit = SettingsModalHit::Toggle(*id);
            let is_hov = hovered == Some(&hit);
            let track_col = if *value {
                if is_hov { accent.with_alpha(230) } else { accent }
            } else if is_hov {
                border.with_alpha(220)
            } else {
                bg
            };
            canvas.fill_rounded_rect(sw_x, sw_y, sw_w, sw_h, sw_h * 0.5, track_col);
            if !*value {
                canvas.stroke_rounded_rect(sw_x, sw_y, sw_w, sw_h, sw_h * 0.5, 1.0 * scale, border);
            }
            let knob_pad = 3.0 * scale;
            let knob_d = sw_h - knob_pad * 2.0;
            let knob_x = if *value {
                sw_x + sw_w - knob_pad - knob_d
            } else {
                sw_x + knob_pad
            };
            canvas.fill_rounded_rect(
                knob_x,
                sw_y + knob_pad,
                knob_d,
                knob_d,
                knob_d * 0.5,
                if *value { accent_text } else { text_secondary },
            );
            push_clipped_hit(hits, UiRect::new(x, y, w, h), hit);
        }
        SettingRow::Stepper {
            id,
            label,
            desc,
            display,
            can_dec,
            can_inc,
        } => {
            let btn_sz = 26.0 * scale;
            let val_w = 64.0 * scale;
            let ctrl_w = btn_sz * 2.0 + val_w + 8.0 * scale;
            let ctrl_x = x + w - ctrl_w;
            let ctrl_y = y + (h - btn_sz) * 0.5;
            let text_w = (ctrl_x - x - 12.0 * scale).max(80.0 * scale);

            if let Some(d) = desc {
                text_engine.draw_text_ellipsized(
                    canvas,
                    label,
                    x.round() as i32,
                    (y + 6.0 * scale).round() as i32,
                    text_w.round() as i32,
                    (18.0 * scale).round() as i32,
                    label_style,
                );
                text_engine.draw_text_ellipsized(
                    canvas,
                    d,
                    x.round() as i32,
                    (y + 25.0 * scale).round() as i32,
                    text_w.round() as i32,
                    (16.0 * scale).round() as i32,
                    desc_style,
                );
            } else {
                text_engine.draw_text_ellipsized(
                    canvas,
                    label,
                    x.round() as i32,
                    y.round() as i32,
                    text_w.round() as i32,
                    h.round() as i32,
                    label_style,
                );
            }

            let dec_rect = UiRect::new(ctrl_x, ctrl_y, btn_sz, btn_sz);
            let inc_rect = UiRect::new(ctrl_x + btn_sz + val_w + 8.0 * scale, ctrl_y, btn_sz, btn_sz);
            let dec_hit = SettingsModalHit::Step(*id, -1);
            let inc_hit = SettingsModalHit::Step(*id, 1);

            for (rect, sym, enabled, hit) in [
                (dec_rect, "−", *can_dec, dec_hit),
                (inc_rect, "+", *can_inc, inc_hit),
            ] {
                let is_hov = enabled && hovered == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    5.0 * scale,
                    if is_hov { border } else { bg },
                );
                canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0 * scale, 1.0 * scale, border);
                text_engine.draw_text(
                    canvas,
                    sym,
                    rect.x.round() as i32,
                    rect.y.round() as i32,
                    rect.w.round() as i32,
                    rect.h.round() as i32,
                    TextStyle {
                        font_family: Some(&theme.typography.ui_font),
                        monospace: false,
                        size: 13.5 * scale,
                        bold: true,
                        color: if enabled { text_primary } else { text_muted.with_alpha(110) },
                        align: TextAlign::Center,
                    },
                );
                if enabled {
                    push_clipped_hit(hits, rect, hit);
                }
            }

            text_engine.draw_text(
                canvas,
                display,
                (ctrl_x + btn_sz + 4.0 * scale).round() as i32,
                ctrl_y.round() as i32,
                val_w.round() as i32,
                btn_sz.round() as i32,
                TextStyle {
                    font_family: Some(&theme.typography.mono_font),
                    monospace: true,
                    size: 11.5 * scale,
                    bold: true,
                    color: text_primary,
                    align: TextAlign::Center,
                },
            );
        }
        SettingRow::Choice {
            id,
            label,
            desc,
            options,
            selected,
        } => {
            text_engine.draw_text_ellipsized(
                canvas,
                label,
                x.round() as i32,
                (y + 4.0 * scale).round() as i32,
                w.round() as i32,
                (18.0 * scale).round() as i32,
                label_style,
            );
            let mut py = y + 24.0 * scale;
            if let Some(d) = desc {
                text_engine.draw_text_ellipsized(
                    canvas,
                    d,
                    x.round() as i32,
                    (y + 21.0 * scale).round() as i32,
                    w.round() as i32,
                    (15.0 * scale).round() as i32,
                    desc_style,
                );
                py = y + 38.0 * scale;
            }

            let pill_h = 26.0 * scale;
            let gap = 6.0 * scale;
            let pill_style = TextStyle {
                font_family: Some(&theme.typography.ui_font),
                monospace: false,
                size: 11.5 * scale,
                bold: false,
                color: text_primary,
                align: TextAlign::Center,
            };
            let mut px = x;
            for (val, opt_label) in options {
                let pw = (text_engine.measure_width(opt_label, pill_style) + 18.0 * scale)
                    .clamp(48.0 * scale, w);
                if px > x && px + pw > x + w {
                    px = x;
                    py += pill_h + gap;
                }
                let rect = UiRect::new(px, py, pw, pill_h);
                let is_sel = val == selected;
                let hit = SettingsModalHit::Choice(*id, val.clone());
                let is_hov = hovered == Some(&hit);

                let fill = if is_sel {
                    accent
                } else if is_hov {
                    border
                } else {
                    bg
                };
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0 * scale, fill);
                if !is_sel {
                    canvas.stroke_rounded_rect(
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        5.0 * scale,
                        1.0 * scale,
                        border,
                    );
                }
                text_engine.draw_text_ellipsized(
                    canvas,
                    opt_label,
                    (rect.x + 4.0 * scale).round() as i32,
                    rect.y.round() as i32,
                    (rect.w - 8.0 * scale).round() as i32,
                    rect.h.round() as i32,
                    TextStyle {
                        color: if is_sel { accent_text } else { text_primary },
                        bold: is_sel,
                        ..pill_style
                    },
                );
                push_clipped_hit(hits, rect, hit);
                px += pw + gap;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_modal_renders_and_hit_tests_controls() {
        let mut canvas = Canvas::new(900, 700).expect("canvas");
        let mut text = TextEngine::new();
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml"))
            .expect("theme");
        let mut modal = SettingsModalState::new();
        modal.open();

        let rows = vec![
            SettingRow::Section {
                title: "Shortcuts".into(),
            },
            SettingRow::Choice {
                id: 1,
                label: "Pane Focus".into(),
                desc: Some("Switches active split pane".into()),
                options: vec![
                    ("both".into(), "Both".into()),
                    ("alt-arrows".into(), "Alt+Arrows".into()),
                ],
                selected: "both".into(),
            },
            SettingRow::Stepper {
                id: 2,
                label: "Font Size".into(),
                desc: None,
                display: "12.5 pt".into(),
                can_dec: true,
                can_inc: true,
            },
            SettingRow::Toggle {
                id: 3,
                label: "Confirm Close".into(),
                desc: None,
                value: true,
            },
        ];

        modal.render(
            &mut canvas,
            &mut text,
            900.0,
            700.0,
            2.0,
            &theme,
            "Terminal Settings",
            "~/.config/vexel/apps/term.kdl",
            "Reset",
            "Done",
            &rows,
        );

        assert!(modal.card_rect.w > 200.0 && modal.card_rect.h > 200.0);
        // Backdrop click outside card closes modal
        let (_, outside_act) = modal.on_pointer_press(4.0, 4.0, 2.0);
        assert_eq!(outside_act, Some(SettingsModalHit::Close));

        // Verify all interactive hits exist
        assert!(modal.hits.iter().any(|(_, h)| *h == SettingsModalHit::Reset));
        assert!(modal.hits.iter().any(|(_, h)| *h == SettingsModalHit::Toggle(3)));
        assert!(modal.hits.iter().any(|(_, h)| *h == SettingsModalHit::Step(2, 1)));
        assert!(modal
            .hits
            .iter()
            .any(|(_, h)| *h == SettingsModalHit::Choice(1, "alt-arrows".into())));
    }
}
