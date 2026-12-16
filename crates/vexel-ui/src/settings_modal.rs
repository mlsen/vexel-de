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

#[derive(Debug, Clone, PartialEq, Eq)]
enum ModalHit {
    External(SettingsModalHit),
    SelectSection(usize),
    ToggleDropdown(u16),
    DropdownChoice(u16, String),
    DismissDropdown,
}

#[derive(Debug, Clone)]
struct OpenDropdownOverlay {
    id: u16,
    anchor: UiRect,
    options: Vec<(String, String)>,
    selected: String,
}

/// Reusable state, scrolling, hit-testing, and rendering for a native VEXEL in-app settings modal
/// (`Ctrl+,`).
///
/// Uses the Design B ("Linear / Pro Minimal") visual language:
/// - Automatic left sidebar navigation when 2+ `SettingRow::Section` headers are provided
/// - Open hairline rows without boxed pills
/// - Crisp rectangular switches, connected steppers, underline tabs (2-3 short choices),
///   floating scrollable dropdowns (4+ choices or wide labels), and flat action buttons.
#[derive(Debug, Default)]
pub struct SettingsModalState {
    pub open: bool,
    pub active_section: usize,
    section_count: usize,
    pub scroll: f32,
    pub max_scroll: f32,
    pub hovered: Option<SettingsModalHit>,
    hovered_internal: Option<ModalHit>,
    hovered_idx: Option<usize>,
    pub card_rect: UiRect,
    hits: Vec<(UiRect, ModalHit)>,
    scrollbar: Option<ScrollbarMetrics>,
    hovered_scrollbar: bool,
    dragging_scrollbar: Option<f32>,
    open_dropdown: Option<u16>,
    dropdown_scroll: f32,
    dropdown_max_scroll: f32,
    dropdown_rect: UiRect,
}

impl SettingsModalState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open(&mut self) {
        self.open = true;
        self.active_section = 0;
        self.scroll = 0.0;
        self.hovered = None;
        self.hovered_internal = None;
        self.hovered_idx = None;
        self.dragging_scrollbar = None;
        self.open_dropdown = None;
        self.dropdown_scroll = 0.0;
        self.dropdown_max_scroll = 0.0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.hovered = None;
        self.hovered_internal = None;
        self.hovered_idx = None;
        self.hovered_scrollbar = false;
        self.dragging_scrollbar = None;
        self.open_dropdown = None;
        self.dropdown_scroll = 0.0;
        self.dropdown_max_scroll = 0.0;
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Closes an open dropdown first, or closes the modal if no dropdown is open.
    /// Returns `true` if a redraw is needed.
    pub fn dismiss_or_close(&mut self) -> bool {
        if self.open_dropdown.take().is_some() {
            self.dropdown_scroll = 0.0;
            return true;
        }
        if self.open {
            self.close();
            return true;
        }
        false
    }

    /// Navigates the modal's left sidebar sections by `delta` (`-1` = up, `+1` = down).
    /// Returns `true` if the active section changed.
    pub fn step_section(&mut self, delta: isize) -> bool {
        if self.section_count < 2 {
            return false;
        }
        let next = (self.active_section as isize + delta).clamp(0, self.section_count as isize - 1)
            as usize;
        self.select_section(next)
    }

    /// Selects a specific sidebar section index, resetting body scroll & open dropdown.
    pub fn select_section(&mut self, idx: usize) -> bool {
        if self.section_count < 2 {
            return false;
        }
        let clamped = idx.min(self.section_count - 1);
        if self.active_section != clamped || self.open_dropdown.is_some() {
            self.active_section = clamped;
            self.scroll = 0.0;
            self.open_dropdown = None;
            self.dropdown_scroll = 0.0;
            true
        } else {
            false
        }
    }

    pub fn scroll_by(&mut self, delta_px: f32) -> bool {
        if self.open_dropdown.is_some() {
            if self.dropdown_max_scroll <= 0.5 {
                return false;
            }
            let next = (self.dropdown_scroll + delta_px).clamp(0.0, self.dropdown_max_scroll);
            if (next - self.dropdown_scroll).abs() > 0.25 {
                self.dropdown_scroll = next;
                return true;
            }
            return false;
        }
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

        let sb_hov = self.open_dropdown.is_none()
            && self
                .scrollbar
                .is_some_and(|sb| sb.hit_test(px, py, 5.0 * scale) != ScrollbarHit::None);
        let (next_idx, next_internal) = if sb_hov {
            (None, None)
        } else {
            self.hit_test_indexed(px, py)
        };
        let next_ext = match &next_internal {
            Some(ModalHit::External(h)) => Some(h.clone()),
            Some(ModalHit::DropdownChoice(id, v)) => Some(SettingsModalHit::Choice(*id, v.clone())),
            _ => None,
        };
        let changed = sb_hov != self.hovered_scrollbar
            || next_internal != self.hovered_internal
            || next_idx != self.hovered_idx;
        self.hovered_scrollbar = sb_hov;
        self.hovered_internal = next_internal;
        self.hovered = next_ext;
        self.hovered_idx = next_idx;
        changed
    }

    /// Handles a left-button press in physical buffer pixels.
    /// Returns `(needs_redraw, optional_action)`.
    pub fn on_pointer_press(
        &mut self,
        px: f32,
        py: f32,
        scale: f32,
    ) -> (bool, Option<SettingsModalHit>) {
        // When a dropdown is open, handle clicks against the overlay first
        if self.open_dropdown.is_some() {
            if let Some(hit) = self.hit_test_internal(px, py) {
                match hit {
                    ModalHit::DropdownChoice(id, val) => {
                        self.open_dropdown = None;
                        self.dropdown_scroll = 0.0;
                        return (true, Some(SettingsModalHit::Choice(id, val)));
                    }
                    ModalHit::ToggleDropdown(id) => {
                        if self.open_dropdown == Some(id) {
                            self.open_dropdown = None;
                        } else {
                            self.open_dropdown = Some(id);
                            self.dropdown_scroll = 0.0;
                        }
                        return (true, None);
                    }
                    ModalHit::DismissDropdown => {
                        self.open_dropdown = None;
                        self.dropdown_scroll = 0.0;
                        return (true, None);
                    }
                    _ => {}
                }
            }
            self.open_dropdown = None;
            self.dropdown_scroll = 0.0;
            return (true, None);
        }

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

        if let Some(hit) = self.hit_test_internal(px, py) {
            match hit {
                ModalHit::External(ext) => return (true, Some(ext)),
                ModalHit::SelectSection(idx) => {
                    if self.active_section != idx {
                        self.active_section = idx;
                        self.scroll = 0.0;
                        self.open_dropdown = None;
                        return (true, None);
                    }
                    return (false, None);
                }
                ModalHit::ToggleDropdown(id) => {
                    if self.open_dropdown == Some(id) {
                        self.open_dropdown = None;
                    } else {
                        self.open_dropdown = Some(id);
                        self.dropdown_scroll = 0.0;
                    }
                    return (true, None);
                }
                ModalHit::DropdownChoice(id, val) => {
                    self.open_dropdown = None;
                    return (true, Some(SettingsModalHit::Choice(id, val)));
                }
                ModalHit::DismissDropdown => {
                    self.open_dropdown = None;
                    return (true, None);
                }
            }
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
        let changed = self.hovered.is_some()
            || self.hovered_internal.is_some()
            || self.hovered_idx.is_some()
            || self.hovered_scrollbar;
        self.hovered = None;
        self.hovered_internal = None;
        self.hovered_idx = None;
        self.hovered_scrollbar = false;
        changed
    }

    fn hit_test_indexed(&self, px: f32, py: f32) -> (Option<usize>, Option<ModalHit>) {
        for (idx, (rect, hit)) in self.hits.iter().enumerate().rev() {
            if rect.contains(px, py) {
                return (Some(idx), Some(hit.clone()));
            }
        }
        (None, None)
    }

    fn hit_test_internal(&self, px: f32, py: f32) -> Option<ModalHit> {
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
        self.dropdown_max_scroll = 0.0;
        self.dropdown_rect = UiRect::default();

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(30, 30, 46, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(49, 50, 68, 255));
        let bg_deep = Color::from_hex_or(&theme.colors.titlebar, Color::rgba(24, 24, 37, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(69, 71, 90, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(203, 166, 247, 255));
        let accent_text =
            Color::from_hex_or(&theme.colors.accent_text, Color::rgba(17, 17, 27, 255));
        let text_primary =
            Color::from_hex_or(&theme.colors.text_primary, Color::rgba(205, 214, 244, 255));
        let text_secondary = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(173, 181, 209, 255),
        );
        let text_muted =
            Color::from_hex_or(&theme.colors.text_muted, Color::rgba(152, 158, 184, 255));
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(243, 139, 168, 255));

        // Backdrop scrim
        canvas.fill_rect(0.0, 0.0, win_w, win_h, Color::rgba(0, 0, 0, 150));

        // Group rows into sections when 2+ Section headers exist
        let sections = group_into_sections(rows);
        let use_sidebar = sections.len() >= 2 && win_w >= 460.0 * scale;
        self.section_count = if use_sidebar { sections.len() } else { 0 };
        if use_sidebar {
            self.active_section = self.active_section.min(sections.len().saturating_sub(1));
        }

        let visible_rows: Vec<&SettingRow> = if use_sidebar {
            sections[self.active_section].1.clone()
        } else {
            rows.iter().collect()
        };
        let active_section_title: Option<&str> = if use_sidebar {
            Some(sections[self.active_section].0.as_str())
        } else {
            None
        };

        let pad = 20.0 * scale;
        let nav_w = if use_sidebar { 164.0 * scale } else { 0.0 };
        let ideal_card_w = if use_sidebar {
            680.0 * scale
        } else {
            540.0 * scale
        };
        let card_w = ideal_card_w.min((win_w - 28.0 * scale).max(300.0 * scale));
        let header_h = 54.0 * scale;
        let footer_h = 50.0 * scale;
        let max_card_h = (win_h - 28.0 * scale).max(240.0 * scale);
        let sb_w = 5.0 * scale;
        let content_x = (win_w - card_w) * 0.5 + nav_w + pad;
        let content_w = (card_w - nav_w - pad * 2.0 - sb_w - 6.0 * scale).max(160.0 * scale);

        let tab_style = TextStyle {
            font_family: Some(&theme.typography.ui_font),
            monospace: false,
            size: 11.5 * scale,
            bold: false,
            color: text_primary,
            align: TextAlign::Center,
        };

        // Measure visible body height
        let sec_hdr_h = if active_section_title.is_some() {
            30.0 * scale
        } else {
            0.0
        };
        let mut row_heights: Vec<f32> = Vec::with_capacity(visible_rows.len());
        let mut total_body_h = 10.0 * scale + sec_hdr_h;
        for row in &visible_rows {
            let rh = measure_row_height(row, text_engine, content_w, scale, tab_style);
            row_heights.push(rh);
            total_body_h += rh;
        }
        total_body_h += 12.0 * scale;

        let min_sidebar_h = if use_sidebar {
            (sections.len() as f32 * 34.0 + 40.0) * scale
        } else {
            0.0
        };
        let desired_body_h = total_body_h.max(min_sidebar_h).max(if use_sidebar {
            300.0 * scale
        } else {
            120.0 * scale
        });
        let card_h = (header_h + desired_body_h + footer_h)
            .min(max_card_h)
            .max(200.0 * scale);
        let cx = (win_w - card_w) * 0.5;
        let cy = (win_h - card_h) * 0.5;
        let radius = (theme.geometry.popover_radius as f32 * scale).max(8.0 * scale);
        self.card_rect = UiRect::new(cx, cy, card_w, card_h);

        let body_top = cy + header_h;
        let body_bottom = cy + card_h - footer_h;
        let body_h = (body_bottom - body_top).max(24.0 * scale);
        self.max_scroll = (total_body_h - body_h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        // Card drop shadow & base fill (flat Design B bg)
        let shadow_alpha = (theme.effects.shadow_strength.clamp(0.1, 0.85) * 200.0).round() as u8;
        canvas.fill_rounded_rect(
            cx,
            cy + 5.0 * scale,
            card_w,
            card_h,
            radius,
            Color::rgba(0, 0, 0, shadow_alpha),
        );
        canvas.fill_rounded_rect(cx, cy, card_w, card_h, radius, bg);

        // Left Sidebar background + navigation items (when 2+ sections)
        if use_sidebar {
            canvas.fill_rect(cx, body_top, nav_w, body_h, bg_deep);
            canvas.fill_rect(
                cx + nav_w - 1.0,
                body_top,
                1.0,
                body_h,
                border.with_alpha(150),
            );

            let mut ny = body_top + 12.0 * scale;
            let item_h = 31.0 * scale;
            let item_gap = 3.0 * scale;
            for (idx, (sec_title, _)) in sections.iter().enumerate() {
                let active = idx == self.active_section;
                let hit = ModalHit::SelectSection(idx);
                let hovered = self.hovered_internal == Some(hit.clone());
                let nx = cx + 8.0 * scale;
                let nw = nav_w - 16.0 * scale;
                let rect = UiRect::new(nx, ny, nw, item_h);

                if active {
                    canvas.fill_rounded_rect(
                        nx,
                        ny,
                        nw,
                        item_h,
                        5.0 * scale,
                        accent.with_alpha(32),
                    );
                    canvas.fill_rounded_rect(
                        nx,
                        ny + 6.0 * scale,
                        2.5 * scale,
                        item_h - 12.0 * scale,
                        1.5 * scale,
                        accent,
                    );
                } else if hovered {
                    canvas.fill_rounded_rect(
                        nx,
                        ny,
                        nw,
                        item_h,
                        5.0 * scale,
                        surface.with_alpha(150),
                    );
                }

                text_engine.draw_text_ellipsized(
                    canvas,
                    sec_title,
                    (nx + 12.0 * scale).round() as i32,
                    ny.round() as i32,
                    (nw - 18.0 * scale).round() as i32,
                    item_h.round() as i32,
                    TextStyle {
                        font_family: Some(&theme.typography.ui_font),
                        monospace: false,
                        size: 12.0 * scale,
                        bold: active,
                        color: if active { text_primary } else { text_secondary },
                        align: TextAlign::Left,
                    },
                );

                if ny + item_h <= body_bottom {
                    self.hits.push((rect, hit));
                }
                ny += item_h + item_gap;
            }
        }

        // 1. Scrollable Body Rows (drawn before header/footer masks so overflow clips cleanly)
        let mut y = body_top + 10.0 * scale - self.scroll;
        let mut dropdown_overlay: Option<OpenDropdownOverlay> = None;

        if let Some(sec_title) = active_section_title {
            if y + sec_hdr_h >= body_top - 4.0 * scale && y <= body_bottom + 4.0 * scale {
                text_engine.draw_text_ellipsized(
                    canvas,
                    &sec_title.to_uppercase(),
                    content_x.round() as i32,
                    (y + 4.0 * scale).round() as i32,
                    content_w.round() as i32,
                    (16.0 * scale).round() as i32,
                    TextStyle {
                        font_family: Some(&theme.typography.ui_font),
                        monospace: false,
                        size: 10.2 * scale,
                        bold: true,
                        color: accent,
                        align: TextAlign::Left,
                    },
                );
                canvas.fill_rect(
                    content_x,
                    y + sec_hdr_h - 4.0 * scale,
                    content_w,
                    1.0,
                    border.with_alpha(140),
                );
            }
            y += sec_hdr_h;
        }

        for (row, &rh) in visible_rows.iter().zip(row_heights.iter()) {
            let row_bottom = y + rh;
            if row_bottom >= body_top - 4.0 * scale && y <= body_bottom + 4.0 * scale {
                if let Some(ov) = draw_setting_row(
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
                    surface,
                    border,
                    accent,
                    accent_text,
                    text_primary,
                    text_secondary,
                    text_muted,
                    err_col,
                    self.open_dropdown,
                    self.hovered_internal.as_ref(),
                    &mut self.hits,
                ) {
                    dropdown_overlay = Some(ov);
                }
            }
            y += rh;
        }

        // Scrollbar inside body
        if self.max_scroll > 0.5 {
            let sb_x = cx + card_w - pad * 0.45 - sb_w;
            if let Some(sb) = ScrollbarMetrics::compute(
                sb_x,
                body_top + 6.0 * scale,
                sb_w,
                (body_h - 12.0 * scale).max(16.0 * scale),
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

        // 2. Solid Header Mask (bg_deep + crisp hairline)
        canvas
            .fill_rounded_rect_corners(cx, cy, card_w, header_h, radius, radius, 0.0, 0.0, bg_deep);
        canvas.fill_rect(cx, body_top - 1.0, card_w, 1.0, border);

        let close_sz = 26.0 * scale;
        let close_rect = UiRect::new(
            cx + card_w - pad - close_sz,
            cy + (header_h - close_sz) * 0.5,
            close_sz,
            close_sz,
        );
        let close_hov = self.hovered_internal == Some(ModalHit::External(SettingsModalHit::Close))
            && self.hovered_idx == Some(self.hits.len());
        if close_hov {
            canvas.fill_rounded_rect(
                close_rect.x,
                close_rect.y,
                close_rect.w,
                close_rect.h,
                5.0 * scale,
                surface,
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
                color: if close_hov {
                    text_primary
                } else {
                    text_secondary
                },
                align: TextAlign::Center,
            },
        );
        self.hits
            .push((close_rect, ModalHit::External(SettingsModalHit::Close)));

        let title_w = (close_rect.x - (cx + pad) - 8.0 * scale).max(80.0 * scale);
        text_engine.draw_text_ellipsized(
            canvas,
            title,
            (cx + pad).round() as i32,
            (cy + 9.0 * scale).round() as i32,
            title_w.round() as i32,
            (20.0 * scale).round() as i32,
            TextStyle {
                font_family: Some(&theme.typography.ui_font),
                monospace: false,
                size: 14.0 * scale,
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
                (cy + 30.0 * scale).round() as i32,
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

        // 3. Solid Footer Mask (bg_deep + crisp hairline)
        canvas.fill_rounded_rect_corners(
            cx,
            body_bottom,
            card_w,
            footer_h,
            0.0,
            0.0,
            radius,
            radius,
            bg_deep,
        );
        canvas.fill_rect(cx, body_bottom, card_w, 1.0, border);

        let btn_h = 28.0 * scale;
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

        // Reset button (left, flat Design B secondary)
        let reset_w = (text_engine.measure_width(reset_label, btn_style) + 22.0 * scale)
            .clamp(92.0 * scale, card_w * 0.45);
        let reset_rect = UiRect::new(cx + pad, btn_y, reset_w, btn_h);
        let reset_hov = self.hovered_internal == Some(ModalHit::External(SettingsModalHit::Reset));
        canvas.fill_rounded_rect(
            reset_rect.x,
            reset_rect.y,
            reset_rect.w,
            reset_rect.h,
            btn_r,
            if reset_hov { surface } else { bg },
        );
        canvas.stroke_rounded_rect(
            reset_rect.x,
            reset_rect.y,
            reset_rect.w,
            reset_rect.h,
            btn_r,
            1.0 * scale,
            if reset_hov { text_muted } else { border },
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
        self.hits
            .push((reset_rect, ModalHit::External(SettingsModalHit::Reset)));

        // Done button (right)
        let done_w = (text_engine.measure_width(done_label, btn_style) + 28.0 * scale)
            .clamp(82.0 * scale, card_w * 0.35);
        let done_rect = UiRect::new(cx + card_w - pad - done_w, btn_y, done_w, btn_h);
        let done_hov = self.hovered_internal == Some(ModalHit::External(SettingsModalHit::Close))
            && self.hovered_idx == Some(self.hits.len());
        canvas.fill_rounded_rect(
            done_rect.x,
            done_rect.y,
            done_rect.w,
            done_rect.h,
            btn_r,
            if done_hov {
                accent.with_alpha(230)
            } else {
                accent
            },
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
        self.hits
            .push((done_rect, ModalHit::External(SettingsModalHit::Close)));

        // Outer crisp border drawn on top of header/footer masks
        canvas.stroke_rounded_rect(cx, cy, card_w, card_h, radius, 1.0 * scale, border);

        // 4. Floating Dropdown Overlay (rendered LAST on top of everything!)
        if let Some(ov) = dropdown_overlay {
            self.render_dropdown_overlay(
                canvas,
                text_engine,
                &ov,
                win_w,
                win_h,
                scale,
                theme,
                bg_deep,
                surface,
                border,
                accent,
                text_primary,
                text_secondary,
            );
        } else if self.open_dropdown.is_some() {
            // Anchor scrolled off-screen or section changed
            self.open_dropdown = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_dropdown_overlay(
        &mut self,
        canvas: &mut Canvas,
        text_engine: &mut TextEngine,
        ov: &OpenDropdownOverlay,
        win_w: f32,
        win_h: f32,
        scale: f32,
        theme: &Theme,
        bg_deep: Color,
        surface: Color,
        border: Color,
        accent: Color,
        text_primary: Color,
        text_secondary: Color,
    ) {
        let item_h = 28.0 * scale;
        let pad = 5.0 * scale;
        let max_vis = 8usize;
        let total_h = ov.options.len() as f32 * item_h;
        let vis_h = (ov.options.len().min(max_vis) as f32 * item_h).max(item_h);
        let menu_w = ov.anchor.w.max(210.0 * scale).min(win_w - 24.0 * scale);
        let menu_h = vis_h + pad * 2.0;

        let mut mx = (ov.anchor.x + ov.anchor.w - menu_w).max(12.0 * scale);
        if mx + menu_w > win_w - 12.0 * scale {
            mx = (win_w - 12.0 * scale - menu_w).max(12.0 * scale);
        }
        let below_y = ov.anchor.y + ov.anchor.h + 4.0 * scale;
        let my = if below_y + menu_h <= win_h - 10.0 * scale {
            below_y
        } else {
            (ov.anchor.y - menu_h - 4.0 * scale).max(10.0 * scale)
        };

        self.dropdown_max_scroll = (total_h - vis_h).max(0.0);
        self.dropdown_scroll = self.dropdown_scroll.clamp(0.0, self.dropdown_max_scroll);
        self.dropdown_rect = UiRect::new(mx, my, menu_w, menu_h);

        // Full-window dismiss backdrop hit first (below trigger & menu items in hit stack)
        self.hits.push((
            UiRect::new(0.0, 0.0, win_w, win_h),
            ModalHit::DismissDropdown,
        ));
        // Re-push trigger hit so clicking it again toggles it closed cleanly
        self.hits.push((ov.anchor, ModalHit::ToggleDropdown(ov.id)));

        // Subtle shadow + popover container
        canvas.fill_rounded_rect(
            mx,
            my + 4.0 * scale,
            menu_w,
            menu_h,
            7.0 * scale,
            Color::rgba(0, 0, 0, 120),
        );
        canvas.fill_rounded_rect(mx, my, menu_w, menu_h, 7.0 * scale, bg_deep);
        canvas.stroke_rounded_rect(mx, my, menu_w, menu_h, 7.0 * scale, 1.0 * scale, border);

        let list_top = my + pad;
        let list_bottom = my + menu_h - pad;
        let has_sb = self.dropdown_max_scroll > 0.5;
        let sb_space = if has_sb { 8.0 * scale } else { 0.0 };
        let row_w = menu_w - pad * 2.0 - sb_space;

        for (i, (val, label)) in ov.options.iter().enumerate() {
            let iy = list_top + i as f32 * item_h - self.dropdown_scroll;
            if iy + item_h <= list_top + 1.0 || iy >= list_bottom - 1.0 {
                continue;
            }
            let rect = UiRect::new(mx + pad, iy, row_w, item_h);
            let is_sel = *val == ov.selected;
            let hit = ModalHit::DropdownChoice(ov.id, val.clone());
            let is_hov = self.hovered_internal == Some(hit.clone());

            if is_sel {
                canvas.fill_rounded_rect(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    4.5 * scale,
                    accent.with_alpha(34),
                );
            } else if is_hov {
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 4.5 * scale, surface);
            }

            text_engine.draw_text_ellipsized(
                canvas,
                label,
                (rect.x + 8.0 * scale).round() as i32,
                rect.y.round() as i32,
                (rect.w - 28.0 * scale).round() as i32,
                rect.h.round() as i32,
                TextStyle {
                    font_family: Some(&theme.typography.ui_font),
                    monospace: false,
                    size: 12.0 * scale,
                    bold: is_sel,
                    color: if is_sel {
                        accent
                    } else if is_hov {
                        text_primary
                    } else {
                        text_secondary
                    },
                    align: TextAlign::Left,
                },
            );

            if is_sel {
                text_engine.draw_text(
                    canvas,
                    "✓",
                    (rect.x + rect.w - 20.0 * scale).round() as i32,
                    rect.y.round() as i32,
                    (16.0 * scale).round() as i32,
                    rect.h.round() as i32,
                    TextStyle {
                        font_family: Some(&theme.typography.ui_font),
                        monospace: false,
                        size: 11.5 * scale,
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
            }

            // Clip hit to visible dropdown viewport
            let y0 = rect.y.max(list_top);
            let y1 = (rect.y + rect.h).min(list_bottom);
            if y1 > y0 + 1.0 {
                self.hits
                    .push((UiRect::new(rect.x, y0, rect.w, y1 - y0), hit));
            }
        }

        if has_sb {
            let track_x = mx + menu_w - pad - 3.5 * scale;
            let track_h = (vis_h - 4.0 * scale).max(12.0 * scale);
            let frac = (vis_h / total_h).clamp(0.15, 1.0);
            let thumb_h = (track_h * frac).max(16.0 * scale);
            let sfrac = (self.dropdown_scroll / self.dropdown_max_scroll).clamp(0.0, 1.0);
            let thumb_y = list_top + 2.0 * scale + (track_h - thumb_h) * sfrac;
            canvas.fill_rounded_rect(track_x, thumb_y, 3.0 * scale, thumb_h, 1.5 * scale, border);
        }
    }
}

fn group_into_sections(rows: &[SettingRow]) -> Vec<(String, Vec<&SettingRow>)> {
    let mut out: Vec<(String, Vec<&SettingRow>)> = Vec::new();
    for row in rows {
        match row {
            SettingRow::Section { title } => {
                out.push((title.clone(), Vec::new()));
            }
            other => {
                if let Some((_, items)) = out.last_mut() {
                    items.push(other);
                } else {
                    out.push(("Allgemein".to_string(), vec![other]));
                }
            }
        }
    }
    out
}

enum ChoiceLayout {
    ActionButtons,
    UnderlineTabs,
    Dropdown,
}

fn classify_choice(
    options: &[(String, String)],
    selected: &str,
    text_engine: &mut TextEngine,
    content_w: f32,
    scale: f32,
    tab_style: TextStyle<'_>,
) -> ChoiceLayout {
    if selected.is_empty() {
        return ChoiceLayout::ActionButtons;
    }
    if options.len() <= 3 {
        let gap = 14.0 * scale;
        let total_w: f32 = options
            .iter()
            .map(|(_, lbl)| text_engine.measure_width(lbl, tab_style) + 6.0 * scale)
            .sum::<f32>()
            + gap * options.len().saturating_sub(1) as f32;
        if total_w <= content_w * 0.56 {
            return ChoiceLayout::UnderlineTabs;
        }
    }
    ChoiceLayout::Dropdown
}

fn measure_row_height(
    row: &SettingRow,
    _text_engine: &mut TextEngine,
    _content_w: f32,
    scale: f32,
    _tab_style: TextStyle<'_>,
) -> f32 {
    match row {
        SettingRow::Section { .. } => 30.0 * scale,
        SettingRow::Toggle { desc, .. }
        | SettingRow::Stepper { desc, .. }
        | SettingRow::Choice { desc, .. } => {
            if desc.is_some() {
                54.0 * scale
            } else {
                44.0 * scale
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_row_label(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    label: &str,
    desc: Option<&str>,
    x: f32,
    y: f32,
    text_w: f32,
    h: f32,
    scale: f32,
    theme: &Theme,
    text_primary: Color,
    text_muted: Color,
) {
    let label_style = TextStyle {
        font_family: Some(&theme.typography.ui_font),
        monospace: false,
        size: 12.5 * scale,
        bold: true,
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

    if let Some(d) = desc {
        text_engine.draw_text_ellipsized(
            canvas,
            label,
            x.round() as i32,
            (y + 8.0 * scale).round() as i32,
            text_w.round() as i32,
            (18.0 * scale).round() as i32,
            label_style,
        );
        text_engine.draw_text_ellipsized(
            canvas,
            d,
            x.round() as i32,
            (y + 28.0 * scale).round() as i32,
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
    surface: Color,
    border: Color,
    accent: Color,
    accent_text: Color,
    text_primary: Color,
    text_secondary: Color,
    text_muted: Color,
    err_col: Color,
    open_dropdown: Option<u16>,
    hovered: Option<&ModalHit>,
    hits: &mut Vec<(UiRect, ModalHit)>,
) -> Option<OpenDropdownOverlay> {
    let push_clipped_hit = |hits: &mut Vec<(UiRect, ModalHit)>, rect: UiRect, hit: ModalHit| {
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
                    size: 10.2 * scale,
                    bold: true,
                    color: accent,
                    align: TextAlign::Left,
                },
            );
            canvas.fill_rect(x, y + h - 2.0 * scale, w, 1.0, border.with_alpha(140));
            None
        }
        SettingRow::Toggle {
            id,
            label,
            desc,
            value,
        } => {
            // Subtle Design B hairline divider
            canvas.fill_rect(x, y + h - 1.0, w, 1.0, border.with_alpha(95));

            // Design B crisp rectangular switch (36x20, radius 5, thumb 14x14 radius 3)
            let sw_w = 36.0 * scale;
            let sw_h = 20.0 * scale;
            let sw_x = x + w - sw_w;
            let sw_y = y + (h - sw_h) * 0.5;
            let text_w = (sw_x - x - 14.0 * scale).max(80.0 * scale);

            draw_row_label(
                canvas,
                text_engine,
                label,
                desc.as_deref(),
                x,
                y,
                text_w,
                h,
                scale,
                theme,
                text_primary,
                text_muted,
            );

            let hit = ModalHit::External(SettingsModalHit::Toggle(*id));
            let is_hov = hovered == Some(&hit);
            let track_col = if *value {
                if is_hov {
                    accent.with_alpha(230)
                } else {
                    accent
                }
            } else if is_hov {
                surface
            } else {
                bg
            };
            canvas.fill_rounded_rect(sw_x, sw_y, sw_w, sw_h, 5.0 * scale, track_col);
            canvas.stroke_rounded_rect(
                sw_x,
                sw_y,
                sw_w,
                sw_h,
                5.0 * scale,
                1.0 * scale,
                if *value {
                    accent
                } else if is_hov {
                    text_muted
                } else {
                    border
                },
            );
            let knob_pad = 3.0 * scale;
            let knob_sz = sw_h - knob_pad * 2.0;
            let knob_x = if *value {
                sw_x + sw_w - knob_pad - knob_sz
            } else {
                sw_x + knob_pad
            };
            canvas.fill_rounded_rect(
                knob_x,
                sw_y + knob_pad,
                knob_sz,
                knob_sz,
                3.0 * scale,
                if *value { accent_text } else { text_muted },
            );
            push_clipped_hit(hits, UiRect::new(x, y, w, h), hit);
            None
        }
        SettingRow::Stepper {
            id,
            label,
            desc,
            display,
            can_dec,
            can_inc,
        } => {
            canvas.fill_rect(x, y + h - 1.0, w, 1.0, border.with_alpha(95));

            // Design B connected stepper: [ − | value | + ]
            let btn_w = 28.0 * scale;
            let btn_h = 28.0 * scale;
            let val_w = 68.0 * scale;
            let ctrl_w = btn_w * 2.0 + val_w;
            let ctrl_x = x + w - ctrl_w;
            let ctrl_y = y + (h - btn_h) * 0.5;
            let text_w = (ctrl_x - x - 14.0 * scale).max(80.0 * scale);

            draw_row_label(
                canvas,
                text_engine,
                label,
                desc.as_deref(),
                x,
                y,
                text_w,
                h,
                scale,
                theme,
                text_primary,
                text_muted,
            );

            canvas.fill_rounded_rect(ctrl_x, ctrl_y, ctrl_w, btn_h, 5.0 * scale, bg);
            let dec_rect = UiRect::new(ctrl_x, ctrl_y, btn_w, btn_h);
            let inc_rect = UiRect::new(ctrl_x + btn_w + val_w, ctrl_y, btn_w, btn_h);
            let dec_hit = ModalHit::External(SettingsModalHit::Step(*id, -1));
            let inc_hit = ModalHit::External(SettingsModalHit::Step(*id, 1));

            for (rect, sym, enabled, hit, is_left) in [
                (dec_rect, "−", *can_dec, dec_hit, true),
                (inc_rect, "+", *can_inc, inc_hit, false),
            ] {
                let is_hov = enabled && hovered == Some(&hit);
                if is_hov {
                    if is_left {
                        canvas.fill_rounded_rect_corners(
                            rect.x,
                            rect.y,
                            rect.w,
                            rect.h,
                            5.0 * scale,
                            0.0,
                            0.0,
                            5.0 * scale,
                            surface,
                        );
                    } else {
                        canvas.fill_rounded_rect_corners(
                            rect.x,
                            rect.y,
                            rect.w,
                            rect.h,
                            0.0,
                            5.0 * scale,
                            5.0 * scale,
                            0.0,
                            surface,
                        );
                    }
                }
                text_engine.draw_text(
                    canvas,
                    sym,
                    rect.x.round() as i32,
                    rect.y.round() as i32,
                    rect.w.round() as i32,
                    rect.h.round() as i32,
                    TextStyle {
                        font_family: Some(&theme.typography.mono_font),
                        monospace: true,
                        size: 13.5 * scale,
                        bold: true,
                        color: if enabled {
                            text_primary
                        } else {
                            text_muted.with_alpha(100)
                        },
                        align: TextAlign::Center,
                    },
                );
                if enabled {
                    push_clipped_hit(hits, rect, hit);
                }
            }

            // Inner vertical hairlines
            canvas.fill_rect(
                ctrl_x + btn_w,
                ctrl_y + 1.0,
                1.0,
                btn_h - 2.0,
                border.with_alpha(140),
            );
            canvas.fill_rect(
                ctrl_x + btn_w + val_w,
                ctrl_y + 1.0,
                1.0,
                btn_h - 2.0,
                border.with_alpha(140),
            );
            canvas.stroke_rounded_rect(
                ctrl_x,
                ctrl_y,
                ctrl_w,
                btn_h,
                5.0 * scale,
                1.0 * scale,
                border,
            );

            text_engine.draw_text(
                canvas,
                display,
                (ctrl_x + btn_w).round() as i32,
                ctrl_y.round() as i32,
                val_w.round() as i32,
                btn_h.round() as i32,
                TextStyle {
                    font_family: Some(&theme.typography.mono_font),
                    monospace: true,
                    size: 11.5 * scale,
                    bold: true,
                    color: text_primary,
                    align: TextAlign::Center,
                },
            );
            None
        }
        SettingRow::Choice {
            id,
            label,
            desc,
            options,
            selected,
        } => {
            canvas.fill_rect(x, y + h - 1.0, w, 1.0, border.with_alpha(95));

            let tab_style = TextStyle {
                font_family: Some(&theme.typography.ui_font),
                monospace: false,
                size: 11.5 * scale,
                bold: false,
                color: text_secondary,
                align: TextAlign::Center,
            };

            match classify_choice(options, selected, text_engine, w, scale, tab_style) {
                ChoiceLayout::ActionButtons => {
                    // Right-aligned flat Design B secondary buttons (e.g. Profile: New / Duplicate / Delete)
                    let btn_h = 26.0 * scale;
                    let btn_y = y + (h - btn_h) * 0.5;
                    let gap = 6.0 * scale;
                    let widths: Vec<f32> = options
                        .iter()
                        .map(|(_, lbl)| {
                            (text_engine.measure_width(lbl, tab_style) + 18.0 * scale)
                                .clamp(54.0 * scale, 120.0 * scale)
                        })
                        .collect();
                    let total_w: f32 =
                        widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
                    let start_x = (x + w - total_w).max(x + 90.0 * scale);
                    let text_w = (start_x - x - 12.0 * scale).max(70.0 * scale);

                    draw_row_label(
                        canvas,
                        text_engine,
                        label,
                        desc.as_deref(),
                        x,
                        y,
                        text_w,
                        h,
                        scale,
                        theme,
                        text_primary,
                        text_muted,
                    );

                    let mut bx = start_x;
                    for ((val, opt_lbl), bw) in options.iter().zip(widths.iter()) {
                        let rect = UiRect::new(bx, btn_y, *bw, btn_h);
                        let hit = ModalHit::External(SettingsModalHit::Choice(*id, val.clone()));
                        let is_hov = hovered == Some(&hit);
                        let is_danger = val == "del" || val == "delete";
                        let bcol = if is_danger {
                            if is_hov {
                                err_col
                            } else {
                                err_col.with_alpha(130)
                            }
                        } else if is_hov {
                            text_muted
                        } else {
                            border
                        };
                        let fill = if is_danger && is_hov {
                            err_col.with_alpha(38)
                        } else if is_hov {
                            surface
                        } else {
                            bg
                        };
                        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0 * scale, fill);
                        canvas.stroke_rounded_rect(
                            rect.x,
                            rect.y,
                            rect.w,
                            rect.h,
                            5.0 * scale,
                            1.0 * scale,
                            bcol,
                        );
                        text_engine.draw_text_ellipsized(
                            canvas,
                            opt_lbl,
                            (rect.x + 4.0 * scale).round() as i32,
                            rect.y.round() as i32,
                            (rect.w - 8.0 * scale).round() as i32,
                            rect.h.round() as i32,
                            TextStyle {
                                color: if is_danger { err_col } else { text_primary },
                                ..tab_style
                            },
                        );
                        push_clipped_hit(hits, rect, hit);
                        bx += *bw + gap;
                    }
                    None
                }
                ChoiceLayout::UnderlineTabs => {
                    // Design B Underline Tab Selector (zero pills!)
                    let gap = 14.0 * scale;
                    let widths: Vec<f32> = options
                        .iter()
                        .map(|(_, lbl)| text_engine.measure_width(lbl, tab_style) + 6.0 * scale)
                        .collect();
                    let total_w: f32 =
                        widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
                    let start_x = x + w - total_w;
                    let text_w = (start_x - x - 14.0 * scale).max(80.0 * scale);

                    draw_row_label(
                        canvas,
                        text_engine,
                        label,
                        desc.as_deref(),
                        x,
                        y,
                        text_w,
                        h,
                        scale,
                        theme,
                        text_primary,
                        text_muted,
                    );

                    let tab_h = 26.0 * scale;
                    let tab_y = y + (h - tab_h) * 0.5;
                    // Subtle shared baseline hairline under all tabs
                    canvas.fill_rect(
                        start_x,
                        tab_y + tab_h - 1.0,
                        total_w,
                        1.0,
                        border.with_alpha(140),
                    );

                    let mut tx = start_x;
                    for ((val, opt_lbl), tw) in options.iter().zip(widths.iter()) {
                        let rect = UiRect::new(tx, tab_y, *tw, tab_h);
                        let is_sel = val == selected;
                        let hit = ModalHit::External(SettingsModalHit::Choice(*id, val.clone()));
                        let is_hov = hovered == Some(&hit);

                        text_engine.draw_text(
                            canvas,
                            opt_lbl,
                            rect.x.round() as i32,
                            (rect.y - 1.0 * scale).round() as i32,
                            rect.w.round() as i32,
                            (rect.h - 2.0 * scale).round() as i32,
                            TextStyle {
                                color: if is_sel {
                                    accent
                                } else if is_hov {
                                    text_primary
                                } else {
                                    text_secondary
                                },
                                bold: is_sel,
                                ..tab_style
                            },
                        );

                        if is_sel {
                            canvas.fill_rounded_rect(
                                rect.x,
                                tab_y + tab_h - 2.0 * scale,
                                rect.w,
                                2.0 * scale,
                                1.0 * scale,
                                accent,
                            );
                        } else if is_hov {
                            canvas.fill_rect(
                                rect.x,
                                tab_y + tab_h - 1.5 * scale,
                                rect.w,
                                1.5 * scale,
                                text_muted.with_alpha(140),
                            );
                        }
                        push_clipped_hit(hits, rect, hit);
                        tx += *tw + gap;
                    }
                    None
                }
                ChoiceLayout::Dropdown => {
                    // Design B Right-aligned Select Field with floating dropdown menu
                    let dd_w = (w * 0.44).clamp(170.0 * scale, 230.0 * scale);
                    let dd_h = 28.0 * scale;
                    let dd_x = x + w - dd_w;
                    let dd_y = y + (h - dd_h) * 0.5;
                    let text_w = (dd_x - x - 14.0 * scale).max(80.0 * scale);

                    draw_row_label(
                        canvas,
                        text_engine,
                        label,
                        desc.as_deref(),
                        x,
                        y,
                        text_w,
                        h,
                        scale,
                        theme,
                        text_primary,
                        text_muted,
                    );

                    let rect = UiRect::new(dd_x, dd_y, dd_w, dd_h);
                    let is_open = open_dropdown == Some(*id);
                    let hit = ModalHit::ToggleDropdown(*id);
                    let is_hov = hovered == Some(&hit);

                    canvas.fill_rounded_rect(
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        5.0 * scale,
                        if is_open || is_hov { surface } else { bg },
                    );
                    canvas.stroke_rounded_rect(
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        5.0 * scale,
                        if is_open { 1.4 * scale } else { 1.0 * scale },
                        if is_open {
                            accent
                        } else if is_hov {
                            text_muted
                        } else {
                            border
                        },
                    );

                    let cur_label = options
                        .iter()
                        .find(|(v, _)| v == selected)
                        .map(|(_, l)| l.as_str())
                        .unwrap_or(selected.as_str());

                    text_engine.draw_text_ellipsized(
                        canvas,
                        cur_label,
                        (rect.x + 10.0 * scale).round() as i32,
                        rect.y.round() as i32,
                        (rect.w - 30.0 * scale).round() as i32,
                        rect.h.round() as i32,
                        TextStyle {
                            font_family: Some(&theme.typography.ui_font),
                            monospace: false,
                            size: 12.0 * scale,
                            bold: false,
                            color: text_primary,
                            align: TextAlign::Left,
                        },
                    );
                    text_engine.draw_text(
                        canvas,
                        if is_open { "▴" } else { "▾" },
                        (rect.x + rect.w - 22.0 * scale).round() as i32,
                        rect.y.round() as i32,
                        (18.0 * scale).round() as i32,
                        rect.h.round() as i32,
                        TextStyle {
                            font_family: Some(&theme.typography.ui_font),
                            monospace: false,
                            size: 11.0 * scale,
                            bold: false,
                            color: if is_open { accent } else { text_muted },
                            align: TextAlign::Center,
                        },
                    );

                    push_clipped_hit(hits, rect, hit);

                    if is_open {
                        Some(OpenDropdownOverlay {
                            id: *id,
                            anchor: rect,
                            options: options.clone(),
                            selected: selected.clone(),
                        })
                    } else {
                        None
                    }
                }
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
        assert!(modal
            .hits
            .iter()
            .any(|(_, h)| *h == ModalHit::External(SettingsModalHit::Reset)));
        assert!(modal
            .hits
            .iter()
            .any(|(_, h)| *h == ModalHit::External(SettingsModalHit::Toggle(3))));
        assert!(modal
            .hits
            .iter()
            .any(|(_, h)| *h == ModalHit::External(SettingsModalHit::Step(2, 1))));
        assert!(modal.hits.iter().any(
            |(_, h)| *h == ModalHit::External(SettingsModalHit::Choice(1, "alt-arrows".into()))
        ));
    }

    #[test]
    fn settings_modal_sidebar_and_dropdown_work() {
        let mut canvas = Canvas::new(1200, 800).expect("canvas");
        let mut text = TextEngine::new();
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("theme");
        let mut modal = SettingsModalState::new();
        modal.open();

        let rows = vec![
            SettingRow::Section {
                title: "Profiles".into(),
            },
            SettingRow::Choice {
                id: 21,
                label: "Actions".into(),
                desc: None,
                options: vec![
                    ("new".into(), "New".into()),
                    ("del".into(), "Delete".into()),
                ],
                selected: String::new(),
            },
            SettingRow::Section {
                title: "Appearance".into(),
            },
            SettingRow::Choice {
                id: 3,
                label: "Theme".into(),
                desc: None,
                options: vec![
                    ("system".into(), "Follow System".into()),
                    ("catppuccin-mocha".into(), "Mocha".into()),
                    ("catppuccin-latte".into(), "Latte".into()),
                    ("tokyo-night".into(), "Tokyo Night".into()),
                    ("nord".into(), "Nord".into()),
                ],
                selected: "catppuccin-mocha".into(),
            },
        ];

        modal.render(
            &mut canvas,
            &mut text,
            1200.0,
            800.0,
            1.0,
            &theme,
            "Terminal Settings",
            "~/.config/vexel/apps/term.kdl",
            "Reset",
            "Done",
            &rows,
        );

        // Sidebar should expose section 1 ("Appearance")
        let sec1_rect = modal
            .hits
            .iter()
            .find(|(_, h)| *h == ModalHit::SelectSection(1))
            .map(|(r, _)| *r)
            .expect("section 1 sidebar hit");

        let (redraw, act) = modal.on_pointer_press(sec1_rect.x + 10.0, sec1_rect.y + 10.0, 1.0);
        assert!(redraw);
        assert_eq!(act, None);
        assert_eq!(modal.active_section, 1);

        // Re-render section 1 -> Theme renders as dropdown trigger
        modal.render(
            &mut canvas,
            &mut text,
            1200.0,
            800.0,
            1.0,
            &theme,
            "Terminal Settings",
            "~/.config/vexel/apps/term.kdl",
            "Reset",
            "Done",
            &rows,
        );
        let dd_rect = modal
            .hits
            .iter()
            .find(|(_, h)| *h == ModalHit::ToggleDropdown(3))
            .map(|(r, _)| *r)
            .expect("dropdown trigger hit");
        let (redraw, act) = modal.on_pointer_press(dd_rect.x + 10.0, dd_rect.y + 10.0, 1.0);
        assert!(redraw);
        assert_eq!(act, None);
        assert_eq!(modal.open_dropdown, Some(3));

        // Re-render with open dropdown -> pick "nord"
        modal.render(
            &mut canvas,
            &mut text,
            1200.0,
            800.0,
            1.0,
            &theme,
            "Terminal Settings",
            "~/.config/vexel/apps/term.kdl",
            "Reset",
            "Done",
            &rows,
        );
        let opt_rect = modal
            .hits
            .iter()
            .find(|(_, h)| *h == ModalHit::DropdownChoice(3, "nord".into()))
            .map(|(r, _)| *r)
            .expect("nord dropdown option");
        let (redraw, act) = modal.on_pointer_press(opt_rect.x + 10.0, opt_rect.y + 10.0, 1.0);
        assert!(redraw);
        assert_eq!(act, Some(SettingsModalHit::Choice(3, "nord".into())));
        assert_eq!(modal.open_dropdown, None);
    }
}
