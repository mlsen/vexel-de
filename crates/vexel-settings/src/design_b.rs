use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextInput, TextStyle, UiRect};

use crate::focus::{DROPDOWN_ROWS, DROPDOWN_ROW_H};
use crate::ui::{SettingsHit, SettingsPage, SettingsRenderer, UiState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownId {
    CursorTheme,
    UiFont,
    MonoFont,
    KbLayout,
    OutputMode,
    OutputScale,
    IdleLock,
    IdleSuspend,
    UpdateInterval,
    Timezone,
    Locale,
    Kernel,
    DefaultApp(usize),
    NewKeybindKind,
}

#[derive(Debug, Clone)]
pub struct DropdownItem {
    pub label: String,
    pub sub: Option<String>,
    pub selected: bool,
    pub hit: SettingsHit,
}

#[derive(Debug, Clone)]
pub struct PendingDropdown {
    pub id: DropdownId,
    pub anchor: UiRect,
    pub items: Vec<DropdownItem>,
    pub searchable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionBtnStyle {
    Secondary,
    Ghost,
    Primary,
    Success,
    Danger,
}

impl SettingsRenderer {
    /// Design B page header (title + muted subtitle), returning the next `y`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_page_header(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        subtitle: &str,
        ui_font: Option<&str>,
        c_text: Color,
        c_muted: Color,
    ) -> f32 {
        text.draw_text_ellipsized(
            canvas,
            title,
            x.round() as i32,
            y.round() as i32,
            w.round() as i32,
            (26.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        if !subtitle.is_empty() {
            text.draw_text_ellipsized(
                canvas,
                subtitle,
                x.round() as i32,
                (y + 26.0 * s).round() as i32,
                w.round() as i32,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            y + 52.0 * s
        } else {
            y + 34.0 * s
        }
    }

    /// Design B open section header: accent-colored uppercase micro-label + hairline divider.
    /// Returns the `y` coordinate immediately below the hairline.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_section_header(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        ui_font: Option<&str>,
        c_accent: Color,
        c_border: Color,
    ) -> f32 {
        text.draw_text_ellipsized(
            canvas,
            &title.to_uppercase(),
            x.round() as i32,
            y.round() as i32,
            w.round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.5 * s,
                bold: true,
                color: c_accent,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let line_y = y + 22.0 * s;
        canvas.fill_rect(x, line_y, w, 1.0, c_border.with_alpha(145));
        self.track_bottom(line_y + 1.0);
        line_y + 1.0
    }

    /// Subtle 1px Design B hairline divider between setting rows.
    pub(crate) fn draw_row_divider(
        &mut self,
        canvas: &mut Canvas,
        x: f32,
        y: f32,
        w: f32,
        c_border: Color,
    ) {
        canvas.fill_rect(x, y, w, 1.0, c_border.with_alpha(95));
        self.track_bottom(y + 1.0);
    }

    /// Draws the left-hand title + optional description of a Design B setting row.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_row_info(
        &self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        title: &str,
        desc: Option<&str>,
        ui_font: Option<&str>,
        c_text: Color,
        c_muted: Color,
    ) {
        if let Some(d) = desc {
            let title_y = y + (h - 36.0 * s).max(8.0 * s) * 0.5;
            text.draw_text_ellipsized(
                canvas,
                title,
                x.round() as i32,
                title_y.round() as i32,
                w.round() as i32,
                (19.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.8 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            text.draw_text_ellipsized(
                canvas,
                d,
                x.round() as i32,
                (title_y + 19.0 * s).round() as i32,
                w.round() as i32,
                (17.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            text.draw_text_ellipsized(
                canvas,
                title,
                x.round() as i32,
                y.round() as i32,
                w.round() as i32,
                h.round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.8 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }
    }

    /// Design B crisp rectangular toggle switch (`36x20`, radius `5`, inner thumb `14x14` radius `3`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_switch(
        &mut self,
        canvas: &mut Canvas,
        s: f32,
        x: f32,
        y: f32,
        on: bool,
        hovered: bool,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_muted: Color,
        hit: SettingsHit,
    ) {
        let sw_w = 36.0 * s;
        let sw_h = 20.0 * s;
        let track_col = if on {
            if hovered {
                c_accent.with_alpha(230)
            } else {
                c_accent
            }
        } else if hovered {
            c_surface
        } else {
            c_bg
        };
        let bcol = if on {
            c_accent
        } else if hovered {
            c_muted
        } else {
            c_border
        };
        canvas.fill_rounded_rect(x, y, sw_w, sw_h, 5.0 * s, track_col);
        canvas.stroke_rounded_rect(x, y, sw_w, sw_h, 5.0 * s, 1.0 * s, bcol);

        let pad = 3.0 * s;
        let thumb_sz = sw_h - pad * 2.0;
        let tx = if on {
            x + sw_w - pad - thumb_sz
        } else {
            x + pad
        };
        canvas.fill_rounded_rect(
            tx,
            y + pad,
            thumb_sz,
            thumb_sz,
            3.0 * s,
            if on { c_accent_txt } else { c_muted },
        );
        self.push_hit(
            x - 4.0 * s,
            y - 4.0 * s,
            sw_w + 8.0 * s,
            sw_h + 8.0 * s,
            hit,
        );
    }

    /// Full Design B toggle row (left title + optional desc, right rectangular switch, bottom hairline).
    /// Returns the next `y`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_switch_row(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        title: &str,
        desc: Option<&str>,
        on: bool,
        hit: SettingsHit,
        hovered: Option<&SettingsHit>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_muted: Color,
        ui_font: Option<&str>,
    ) -> f32 {
        let row_h = if desc.is_some() { 54.0 * s } else { 44.0 * s };
        let sw_w = 36.0 * s;
        let sw_h = 20.0 * s;
        let sw_x = x + w - sw_w;
        let sw_y = y + (row_h - sw_h) * 0.5;
        let is_hov = hovered == Some(&hit);

        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            y,
            (sw_x - x - 16.0 * s).max(80.0 * s),
            row_h,
            title,
            desc,
            ui_font,
            c_text,
            c_muted,
        );
        self.draw_switch(
            canvas,
            s,
            sw_x,
            sw_y,
            on,
            is_hov,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_muted,
            hit,
        );
        self.draw_row_divider(canvas, x, y + row_h - 1.0, w, c_border);
        y + row_h
    }

    /// Design B Underline Tab Selector (zero pills!). Right-aligned at `right_x`.
    /// Returns the leftmost `x` occupied by the tab bar (so caller knows available label width).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_underline_tabs(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        right_x: f32,
        row_y: f32,
        row_h: f32,
        items: &[(&str, bool, SettingsHit)],
        hovered: Option<&SettingsHit>,
        c_border: Color,
        c_accent: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        ui_font: Option<&str>,
    ) -> f32 {
        let tab_style = TextStyle {
            font_family: ui_font,
            size: 12.0 * s,
            bold: false,
            color: c_text_sec,
            align: TextAlign::Center,
            ..Default::default()
        };
        let gap = 14.0 * s;
        let widths: Vec<f32> = items
            .iter()
            .map(|(lbl, _, _)| (text.measure_width(lbl, tab_style) + 8.0 * s).max(32.0 * s))
            .collect();
        let total_w: f32 = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let start_x = right_x - total_w;
        let tab_h = 28.0 * s;
        let tab_y = row_y + (row_h - tab_h) * 0.5;

        // Shared subtle baseline hairline
        canvas.fill_rect(
            start_x,
            tab_y + tab_h - 1.0,
            total_w,
            1.0,
            c_border.with_alpha(140),
        );

        let mut tx = start_x;
        for ((lbl, active, hit), tw) in items.iter().zip(widths.iter()) {
            let is_hov = hovered == Some(hit);
            text.draw_text(
                canvas,
                lbl,
                tx.round() as i32,
                (tab_y - 1.0 * s).round() as i32,
                tw.round() as i32,
                (tab_h - 2.0 * s).round() as i32,
                TextStyle {
                    color: if *active {
                        c_accent
                    } else if is_hov {
                        c_text
                    } else {
                        c_text_sec
                    },
                    bold: *active,
                    ..tab_style
                },
            );
            if *active {
                canvas.fill_rounded_rect(
                    tx,
                    tab_y + tab_h - 2.0 * s,
                    *tw,
                    2.0 * s,
                    1.0 * s,
                    c_accent,
                );
            } else if is_hov {
                canvas.fill_rect(
                    tx,
                    tab_y + tab_h - 1.5 * s,
                    *tw,
                    1.5 * s,
                    c_muted.with_alpha(150),
                );
            }
            self.push_hit(tx - 2.0 * s, tab_y, *tw + 4.0 * s, tab_h, hit.clone());
            tx += *tw + gap;
        }
        start_x
    }

    /// Design B connected stepper `[ − | display | + ]`, right-aligned at `right_x`.
    /// Returns the leftmost `x` occupied by the stepper.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_stepper(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        right_x: f32,
        row_y: f32,
        row_h: f32,
        display: &str,
        can_dec: bool,
        can_inc: bool,
        dec_hit: SettingsHit,
        inc_hit: SettingsHit,
        hovered: Option<&SettingsHit>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_text: Color,
        c_muted: Color,
        mono_font: Option<&str>,
    ) -> f32 {
        let btn_w = 28.0 * s;
        let ctrl_h = 28.0 * s;
        let val_style = TextStyle {
            font_family: mono_font,
            monospace: true,
            size: 11.8 * s,
            bold: true,
            color: c_text,
            align: TextAlign::Center,
        };
        let val_w = (text.measure_width(display, val_style) + 20.0 * s).max(58.0 * s);
        let ctrl_w = btn_w * 2.0 + val_w;
        let cx = right_x - ctrl_w;
        let cy = row_y + (row_h - ctrl_h) * 0.5;

        canvas.fill_rounded_rect(cx, cy, ctrl_w, ctrl_h, 5.0 * s, c_bg);

        let dec_hov = can_dec && hovered == Some(&dec_hit);
        let inc_hov = can_inc && hovered == Some(&inc_hit);

        if dec_hov {
            canvas.fill_rounded_rect_corners(
                cx,
                cy,
                btn_w,
                ctrl_h,
                5.0 * s,
                0.0,
                0.0,
                5.0 * s,
                c_surface,
            );
        }
        if inc_hov {
            canvas.fill_rounded_rect_corners(
                cx + btn_w + val_w,
                cy,
                btn_w,
                ctrl_h,
                0.0,
                5.0 * s,
                5.0 * s,
                0.0,
                c_surface,
            );
        }

        // Inner vertical hairlines
        canvas.fill_rect(
            cx + btn_w,
            cy + 1.0,
            1.0,
            ctrl_h - 2.0,
            c_border.with_alpha(140),
        );
        canvas.fill_rect(
            cx + btn_w + val_w,
            cy + 1.0,
            1.0,
            ctrl_h - 2.0,
            c_border.with_alpha(140),
        );
        canvas.stroke_rounded_rect(cx, cy, ctrl_w, ctrl_h, 5.0 * s, 1.0 * s, c_border);

        text.draw_text(
            canvas,
            "−",
            cx.round() as i32,
            cy.round() as i32,
            btn_w.round() as i32,
            ctrl_h.round() as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 14.0 * s,
                bold: true,
                color: if can_dec {
                    c_text
                } else {
                    c_muted.with_alpha(95)
                },
                align: TextAlign::Center,
            },
        );
        text.draw_text(
            canvas,
            display,
            (cx + btn_w).round() as i32,
            cy.round() as i32,
            val_w.round() as i32,
            ctrl_h.round() as i32,
            val_style,
        );
        text.draw_text(
            canvas,
            "+",
            (cx + btn_w + val_w).round() as i32,
            cy.round() as i32,
            btn_w.round() as i32,
            ctrl_h.round() as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 14.0 * s,
                bold: true,
                color: if can_inc {
                    c_text
                } else {
                    c_muted.with_alpha(95)
                },
                align: TextAlign::Center,
            },
        );

        if can_dec {
            self.push_hit(cx, cy, btn_w, ctrl_h, dec_hit);
        }
        if can_inc {
            self.push_hit(cx + btn_w + val_w, cy, btn_w, ctrl_h, inc_hit);
        }
        cx
    }

    /// Design B horizontal slider with rectangular thumb (`12x16`, radius `3`), optional tick labels,
    /// and right-aligned mono readout. Returns `(left_x, track_rect)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_slider(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        right_x: f32,
        row_y: f32,
        row_h: f32,
        track_w: f32,
        frac: f32,
        readout: &str,
        ticks: &[&str],
        hit: SettingsHit,
        hovered: bool,
        c_bg: Color,
        c_border: Color,
        c_accent: Color,
        c_muted: Color,
        mono_font: Option<&str>,
    ) -> (f32, UiRect) {
        let readout_w = 54.0 * s;
        let gap = 10.0 * s;
        let total_w = track_w + gap + readout_w;
        let sx = right_x - total_w;
        let track_h = 5.0 * s;
        let track_y = if ticks.is_empty() {
            row_y + (row_h - track_h) * 0.5
        } else {
            row_y + row_h * 0.38 - track_h * 0.5
        };

        let clamped = frac.clamp(0.0, 1.0);
        // Track background + filled active segment
        canvas.fill_rounded_rect(
            sx,
            track_y,
            track_w,
            track_h,
            2.5 * s,
            c_border.with_alpha(170),
        );
        let fill_w = (track_w * clamped).max(track_h);
        canvas.fill_rounded_rect(sx, track_y, fill_w, track_h, 2.5 * s, c_accent);

        // Crisp Design B rectangular thumb
        let thumb_w = 11.0 * s;
        let thumb_h = 16.0 * s;
        let thumb_x = (sx + track_w * clamped - thumb_w * 0.5).clamp(sx, sx + track_w - thumb_w);
        let thumb_y = track_y + (track_h - thumb_h) * 0.5;
        canvas.fill_rounded_rect(
            thumb_x - 1.5 * s,
            thumb_y - 1.5 * s,
            thumb_w + 3.0 * s,
            thumb_h + 3.0 * s,
            4.0 * s,
            c_bg,
        );
        canvas.fill_rounded_rect(
            thumb_x,
            thumb_y,
            thumb_w,
            thumb_h,
            3.0 * s,
            if hovered {
                c_accent
            } else {
                c_accent.with_alpha(235)
            },
        );

        // Optional tick labels beneath track
        if !ticks.is_empty() {
            let tick_y = track_y + 11.0 * s;
            let count = ticks.len();
            for (i, t) in ticks.iter().enumerate() {
                let align = if i == 0 {
                    TextAlign::Left
                } else if i + 1 == count {
                    TextAlign::Right
                } else {
                    TextAlign::Center
                };
                let slot_w = (track_w / count.max(1) as f32).max(28.0 * s);
                let tx = if i == 0 {
                    sx
                } else if i + 1 == count {
                    sx + track_w - slot_w
                } else {
                    sx + track_w * (i as f32 / (count - 1).max(1) as f32) - slot_w * 0.5
                };
                text.draw_text(
                    canvas,
                    t,
                    tx.round() as i32,
                    tick_y.round() as i32,
                    slot_w.round() as i32,
                    (13.0 * s).round() as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 9.2 * s,
                        color: c_muted,
                        align,
                        ..Default::default()
                    },
                );
            }
        }

        // Right-aligned mono readout
        text.draw_text(
            canvas,
            readout,
            (sx + track_w + gap).round() as i32,
            row_y.round() as i32,
            readout_w.round() as i32,
            row_h.round() as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 12.0 * s,
                bold: true,
                color: c_accent,
                align: TextAlign::Right,
            },
        );

        let track_rect = UiRect::new(sx, track_y - 8.0 * s, track_w, track_h + 16.0 * s);
        self.push_hit(track_rect.x, track_rect.y, track_rect.w, track_rect.h, hit);
        (sx, UiRect::new(sx, track_y, track_w, track_h))
    }

    /// Design B Select Field trigger (opens floating searchable/scrollable dropdown overlay).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_select_field(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        id: DropdownId,
        display_value: &str,
        is_open: bool,
        hovered: bool,
        searchable: bool,
        items: Vec<DropdownItem>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_text: Color,
        c_muted: Color,
        ui_font: Option<&str>,
    ) {
        let fill = if is_open || hovered { c_surface } else { c_bg };
        let bcol = if is_open {
            c_accent
        } else if hovered {
            c_muted
        } else {
            c_border
        };
        canvas.fill_rounded_rect(x, y, w, h, 5.0 * s, fill);
        canvas.stroke_rounded_rect(
            x,
            y,
            w,
            h,
            5.0 * s,
            if is_open { 1.4 * s } else { 1.0 * s },
            bcol,
        );

        text.draw_text_ellipsized(
            canvas,
            display_value,
            (x + 10.0 * s).round() as i32,
            y.round() as i32,
            (w - 30.0 * s).round() as i32,
            h.round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.2 * s,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text(
            canvas,
            if is_open { "▴" } else { "▾" },
            (x + w - 22.0 * s).round() as i32,
            y.round() as i32,
            (18.0 * s).round() as i32,
            h.round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: if is_open { c_accent } else { c_muted },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        self.push_hit(x, y, w, h, SettingsHit::ToggleDropdown(id));
        if is_open {
            self.pending_dropdown = Some(PendingDropdown {
                id,
                anchor: UiRect::new(x, y, w, h),
                items,
                searchable,
            });
        }
    }

    /// Renders the active floating dropdown menu ON TOP of all content, sidebar & footer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_dropdown_overlay(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        win_w: f32,
        win_h: f32,
        st: &UiState<'_>,
        dd: &PendingDropdown,
        dropdown_filter: &mut TextInput,
        c_bg: Color,
        c_title: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let q = if dd.searchable {
            dropdown_filter.text().trim().to_ascii_lowercase()
        } else {
            String::new()
        };
        let filtered: Vec<&DropdownItem> = dd
            .items
            .iter()
            .filter(|it| {
                q.is_empty()
                    || it.label.to_ascii_lowercase().contains(&q)
                    || it
                        .sub
                        .as_deref()
                        .is_some_and(|sub| sub.to_ascii_lowercase().contains(&q))
            })
            .collect();

        let pad = 6.0 * s;
        let search_h = if dd.searchable { 28.0 * s } else { 0.0 };
        let search_gap = if dd.searchable { 6.0 * s } else { 0.0 };
        self.dropdown_items = filtered
            .iter()
            .map(|item| (item.hit.clone(), item.selected))
            .collect();
        self.dropdown_items_for = dropdown_filter.text().to_string();
        let item_h = DROPDOWN_ROW_H * s;
        let vis_rows = filtered.len().clamp(1, DROPDOWN_ROWS);
        let list_h = vis_rows as f32 * item_h;
        let total_list_h = filtered.len().max(1) as f32 * item_h;

        let menu_w = dd.anchor.w.max(240.0 * s).min(win_w - 24.0 * s);
        let menu_h = pad * 2.0 + search_h + search_gap + list_h;

        let mut mx = (dd.anchor.x + dd.anchor.w - menu_w).max(12.0 * s);
        if mx + menu_w > win_w - 12.0 * s {
            mx = (win_w - 12.0 * s - menu_w).max(12.0 * s);
        }
        let below_y = dd.anchor.y + dd.anchor.h + 5.0 * s;
        let my = if below_y + menu_h <= win_h - 10.0 * s {
            below_y
        } else {
            (dd.anchor.y - menu_h - 5.0 * s).max(10.0 * s)
        };

        self.dropdown_max_scroll = (total_list_h - list_h).max(0.0);
        let scroll_px = st.dropdown_scroll.clamp(0.0, self.dropdown_max_scroll);

        // Full-window backdrop dismiss target (pushed before trigger and menu items)
        self.push_overlay_hit(0.0, 0.0, win_w, win_h, SettingsHit::CloseDropdown);
        self.push_overlay_hit(
            dd.anchor.x,
            dd.anchor.y,
            dd.anchor.w,
            dd.anchor.h,
            SettingsHit::ToggleDropdown(dd.id),
        );

        // Drop shadow + menu panel
        canvas.fill_rounded_rect(
            mx,
            my + 5.0 * s,
            menu_w,
            menu_h,
            7.0 * s,
            Color::rgba(0, 0, 0, 125),
        );
        canvas.fill_rounded_rect(mx, my, menu_w, menu_h, 7.0 * s, c_title);
        canvas.stroke_rounded_rect(mx, my, menu_w, menu_h, 7.0 * s, 1.0 * s, c_border);

        // Optional filter input
        let mut list_top = my + pad;
        if dd.searchable {
            let ph = vexel_i18n::t("common.search");
            let sr = dropdown_filter.render(
                canvas,
                text,
                mx + pad,
                my + pad,
                menu_w - pad * 2.0,
                search_h,
                s,
                st.theme,
                &ph,
                11.5 * s,
                None,
            );
            self.dropdown_filter_draw = Some(sr);
            self.push_overlay_hit(
                mx + pad,
                my + pad,
                menu_w - pad * 2.0,
                search_h,
                SettingsHit::FocusDropdownFilter,
            );
            list_top = my + pad + search_h + search_gap;
        } else {
            self.dropdown_filter_draw = None;
        }

        let list_bottom = list_top + list_h;
        let has_sb = self.dropdown_max_scroll > 0.5;
        let sb_space = if has_sb { 8.0 * s } else { 0.0 };
        let row_w = menu_w - pad * 2.0 - sb_space;

        if filtered.is_empty() {
            text.draw_text(
                canvas,
                "—",
                (mx + pad).round() as i32,
                list_top.round() as i32,
                row_w.round() as i32,
                item_h.round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        } else {
            for (i, item) in filtered.iter().enumerate() {
                let iy = list_top + i as f32 * item_h - scroll_px;
                if iy + item_h <= list_top + 1.0 || iy >= list_bottom - 1.0 {
                    continue;
                }
                let is_hov = st.hovered == Some(&item.hit);
                if item.selected {
                    canvas.fill_rounded_rect(
                        mx + pad,
                        iy,
                        row_w,
                        item_h,
                        4.5 * s,
                        c_accent.with_alpha(34),
                    );
                } else if is_hov {
                    canvas.fill_rounded_rect(mx + pad, iy, row_w, item_h, 4.5 * s, c_surface);
                }

                if st.dropdown_sel == Some(i) {
                    canvas.stroke_rounded_rect(
                        mx + pad + 1.0,
                        iy + 1.0,
                        row_w - 2.0,
                        item_h - 2.0,
                        4.5 * s,
                        1.6 * s,
                        c_accent,
                    );
                }

                let sub_reserve = if item.sub.is_some() {
                    68.0 * s
                } else {
                    22.0 * s
                };
                text.draw_text_ellipsized(
                    canvas,
                    &item.label,
                    (mx + pad + 8.0 * s).round() as i32,
                    iy.round() as i32,
                    (row_w - sub_reserve - 10.0 * s).max(60.0 * s).round() as i32,
                    item_h.round() as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
                        bold: item.selected,
                        color: if item.selected {
                            c_accent
                        } else if is_hov {
                            c_text
                        } else {
                            c_text_sec
                        },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );

                if let Some(sub) = &item.sub {
                    text.draw_text_ellipsized(
                        canvas,
                        sub,
                        (mx + pad + row_w - sub_reserve).round() as i32,
                        iy.round() as i32,
                        (sub_reserve - 20.0 * s).max(20.0 * s).round() as i32,
                        item_h.round() as i32,
                        TextStyle {
                            font_family: mono_font,
                            monospace: true,
                            size: 10.2 * s,
                            color: c_muted,
                            align: TextAlign::Right,
                            ..Default::default()
                        },
                    );
                }

                if item.selected {
                    text.draw_text(
                        canvas,
                        "✓",
                        (mx + pad + row_w - 20.0 * s).round() as i32,
                        iy.round() as i32,
                        (18.0 * s).round() as i32,
                        item_h.round() as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 11.5 * s,
                            bold: true,
                            color: c_accent,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }

                let y0 = iy.max(list_top);
                let y1 = (iy + item_h).min(list_bottom);
                if y1 > y0 + 1.0 {
                    self.push_overlay_hit(mx + pad, y0, row_w, y1 - y0, item.hit.clone());
                }
            }
        }

        if has_sb {
            let track_x = mx + menu_w - pad - 3.5 * s;
            let track_h = (list_h - 4.0 * s).max(12.0 * s);
            let frac = (list_h / total_list_h).clamp(0.15, 1.0);
            let thumb_h = (track_h * frac).max(16.0 * s);
            let sfrac = (scroll_px / self.dropdown_max_scroll).clamp(0.0, 1.0);
            let thumb_y = list_top + 2.0 * s + (track_h - thumb_h) * sfrac;
            canvas.fill_rounded_rect(track_x, thumb_y, 3.0 * s, thumb_h, 1.5 * s, c_border);
        }

        let _ = c_bg;
    }

    /// Design B flat radio card (transparent/accent-tinted, crisp `radius 6`, radio circle + title + desc).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_radio_card(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        title: &str,
        subtitle: &str,
        selected: bool,
        hovered: bool,
        hit: SettingsHit,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_text: Color,
        c_muted: Color,
        ui_font: Option<&str>,
    ) {
        let fill = if selected {
            c_accent.with_alpha(24)
        } else if hovered {
            c_surface.with_alpha(120)
        } else {
            Color::rgba(0, 0, 0, 0)
        };
        if fill.a > 0 {
            canvas.fill_rounded_rect(x, y, w, h, 6.0 * s, fill);
        }
        canvas.stroke_rounded_rect(
            x,
            y,
            w,
            h,
            6.0 * s,
            if selected { 1.5 * s } else { 1.0 * s },
            if selected {
                c_accent
            } else if hovered {
                c_muted
            } else {
                c_border
            },
        );

        let rad = 14.0 * s;
        let rx = x + 12.0 * s;
        let ry = y + 13.0 * s;
        canvas.stroke_rounded_rect(
            rx,
            ry,
            rad,
            rad,
            rad * 0.5,
            1.4 * s,
            if selected { c_accent } else { c_border },
        );
        if selected {
            let dot = 6.0 * s;
            canvas.fill_rounded_rect(
                rx + (rad - dot) * 0.5,
                ry + (rad - dot) * 0.5,
                dot,
                dot,
                dot * 0.5,
                c_accent,
            );
        }

        let tx = rx + rad + 10.0 * s;
        let tw = (w - (tx - x) - 10.0 * s).max(40.0 * s);
        text.draw_text_ellipsized(
            canvas,
            title,
            tx.round() as i32,
            (y + 10.0 * s).round() as i32,
            tw.round() as i32,
            (19.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                bold: true,
                color: if selected { c_accent } else { c_text },
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        if !subtitle.is_empty() {
            text.draw_text_ellipsized(
                canvas,
                subtitle,
                tx.round() as i32,
                (y + 30.0 * s).round() as i32,
                tw.round() as i32,
                (17.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 10.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }
        self.push_hit(x, y, w, h, hit);
    }

    /// Design B crisp flat action button (clearly distinct from toggles/selection pills).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_action_btn(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        style: ActionBtnStyle,
        hovered: bool,
        hit: SettingsHit,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_err: Color,
        ui_font: Option<&str>,
    ) {
        let (fill, bcol, fg, bold) = match style {
            ActionBtnStyle::Secondary => (
                if hovered { c_surface } else { c_bg },
                if hovered { c_muted } else { c_border },
                c_text,
                false,
            ),
            ActionBtnStyle::Ghost => (
                if hovered {
                    c_surface.with_alpha(150)
                } else {
                    Color::rgba(0, 0, 0, 0)
                },
                Color::rgba(0, 0, 0, 0),
                if hovered { c_text } else { c_text_sec },
                false,
            ),
            ActionBtnStyle::Primary => (
                if hovered {
                    c_accent
                } else {
                    c_accent.with_alpha(230)
                },
                c_accent,
                c_accent_txt,
                true,
            ),
            ActionBtnStyle::Success => (
                if hovered { c_ok } else { c_ok.with_alpha(34) },
                c_ok,
                if hovered { c_accent_txt } else { c_ok },
                true,
            ),
            ActionBtnStyle::Danger => (
                if hovered {
                    c_err.with_alpha(44)
                } else {
                    Color::rgba(0, 0, 0, 0)
                },
                if hovered {
                    c_err
                } else {
                    c_err.with_alpha(130)
                },
                c_err,
                false,
            ),
        };

        if fill.a > 0 {
            canvas.fill_rounded_rect(x, y, w, h, 5.0 * s, fill);
        }
        if bcol.a > 0 {
            canvas.stroke_rounded_rect(x, y, w, h, 5.0 * s, 1.0 * s, bcol);
        }
        text.draw_text_ellipsized(
            canvas,
            label,
            (x + 6.0 * s).round() as i32,
            y.round() as i32,
            (w - 12.0 * s).round() as i32,
            h.round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.8 * s,
                bold,
                color: fg,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.push_hit(x, y, w, h, hit);
    }
}

/// Draws crisp minimalist geometric sidebar icons natively on `Canvas` (replacing 2-letter mono pills).
pub fn draw_sidebar_icon(
    canvas: &mut Canvas,
    page: SettingsPage,
    x: f32,
    y: f32,
    sz: f32,
    col: Color,
) {
    let t = (sz * 0.11).max(1.2);
    match page {
        SettingsPage::Appearance => {
            // Half-filled contrast circle
            canvas.stroke_rounded_rect(x + 1.0, y + 1.0, sz - 2.0, sz - 2.0, sz * 0.5, t, col);
            canvas.fill_rounded_rect_corners(
                x + 2.0,
                y + 2.0,
                (sz - 4.0) * 0.5,
                sz - 4.0,
                sz * 0.5,
                0.0,
                0.0,
                sz * 0.5,
                col,
            );
        }
        SettingsPage::Fonts => {
            // Minimalist "T" glyph
            canvas.fill_rect(x + sz * 0.16, y + sz * 0.18, sz * 0.68, t * 1.2, col);
            canvas.fill_rect(x + sz * 0.44, y + sz * 0.18, t * 1.2, sz * 0.66, col);
            canvas.fill_rect(x + sz * 0.30, y + sz * 0.78, sz * 0.40, t, col);
        }
        SettingsPage::Displays => {
            // Monitor rectangle + stand
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.12, sz - 2.0, sz * 0.58, 2.0, t, col);
            canvas.fill_rect(x + sz * 0.44, y + sz * 0.70, t * 1.2, sz * 0.16, col);
            canvas.fill_rect(x + sz * 0.28, y + sz * 0.84, sz * 0.44, t, col);
        }
        SettingsPage::Input => {
            // Keyboard frame + key dots
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.22, sz - 2.0, sz * 0.56, 2.0, t, col);
            for i in 0..4 {
                canvas.fill_rect(
                    x + sz * (0.20 + i as f32 * 0.18),
                    y + sz * 0.38,
                    t * 1.1,
                    t * 1.1,
                    col,
                );
            }
            canvas.fill_rect(x + sz * 0.28, y + sz * 0.58, sz * 0.44, t, col);
        }
        SettingsPage::Desktop => {
            // Desktop frame + taskbar strip at bottom
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.12, sz - 2.0, sz * 0.76, 2.0, t, col);
            canvas.fill_rect(x + 2.0, y + sz * 0.66, sz - 4.0, t, col);
            canvas.fill_rect(x + sz * 0.20, y + sz * 0.74, sz * 0.22, t, col);
        }
        SettingsPage::Keybinds => {
            // Two overlapping keycaps
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.14, sz * 0.54, sz * 0.50, 2.0, t, col);
            canvas.stroke_rounded_rect(
                x + sz * 0.36,
                y + sz * 0.38,
                sz * 0.54,
                sz * 0.50,
                2.0,
                t,
                col,
            );
        }
        SettingsPage::Network => {
            // 3 ascending signal bars
            canvas.fill_rounded_rect(x + sz * 0.14, y + sz * 0.60, sz * 0.16, sz * 0.28, 1.0, col);
            canvas.fill_rounded_rect(x + sz * 0.42, y + sz * 0.38, sz * 0.16, sz * 0.50, 1.0, col);
            canvas.fill_rounded_rect(x + sz * 0.70, y + sz * 0.16, sz * 0.16, sz * 0.72, 1.0, col);
        }
        SettingsPage::Bluetooth => {
            // Clean vertical stem + two stacked triangles/bars (BT rune hint)
            canvas.fill_rect(x + sz * 0.44, y + sz * 0.12, t * 1.2, sz * 0.76, col);
            canvas.stroke_rounded_rect(
                x + sz * 0.44,
                y + sz * 0.18,
                sz * 0.30,
                sz * 0.30,
                2.0,
                t,
                col,
            );
            canvas.stroke_rounded_rect(
                x + sz * 0.44,
                y + sz * 0.50,
                sz * 0.30,
                sz * 0.30,
                2.0,
                t,
                col,
            );
        }
        SettingsPage::Audio => {
            // Speaker + sound wave bars
            canvas.fill_rounded_rect(x + sz * 0.14, y + sz * 0.34, sz * 0.24, sz * 0.32, 1.0, col);
            canvas.fill_rounded_rect(x + sz * 0.34, y + sz * 0.20, sz * 0.18, sz * 0.60, 1.0, col);
            canvas.fill_rect(x + sz * 0.64, y + sz * 0.34, t, sz * 0.32, col);
            canvas.fill_rect(x + sz * 0.80, y + sz * 0.22, t, sz * 0.56, col);
        }
        SettingsPage::Power => {
            // Battery outline + terminal cap + charge fill
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.24, sz * 0.78, sz * 0.52, 2.0, t, col);
            canvas.fill_rect(x + sz * 0.82, y + sz * 0.38, sz * 0.12, sz * 0.24, col);
            canvas.fill_rect(x + sz * 0.20, y + sz * 0.36, sz * 0.38, sz * 0.28, col);
        }
        SettingsPage::DateTime => {
            // Clock circle + hands
            canvas.stroke_rounded_rect(x + 1.0, y + 1.0, sz - 2.0, sz - 2.0, sz * 0.5, t, col);
            canvas.fill_rect(x + sz * 0.46, y + sz * 0.24, t, sz * 0.28, col);
            canvas.fill_rect(x + sz * 0.46, y + sz * 0.48, sz * 0.24, t, col);
        }
        SettingsPage::Apps => {
            // 2x2 crisp app grid
            let g = sz * 0.34;
            canvas.stroke_rounded_rect(x + sz * 0.12, y + sz * 0.12, g, g, 1.5, t, col);
            canvas.stroke_rounded_rect(x + sz * 0.54, y + sz * 0.12, g, g, 1.5, t, col);
            canvas.stroke_rounded_rect(x + sz * 0.12, y + sz * 0.54, g, g, 1.5, t, col);
            canvas.stroke_rounded_rect(x + sz * 0.54, y + sz * 0.54, g, g, 1.5, t, col);
        }
        SettingsPage::Printers => {
            // Printer body + paper tray
            canvas.stroke_rounded_rect(
                x + sz * 0.24,
                y + sz * 0.12,
                sz * 0.52,
                sz * 0.24,
                1.0,
                t,
                col,
            );
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.34, sz - 2.0, sz * 0.36, 2.0, t, col);
            canvas.fill_rect(x + sz * 0.26, y + sz * 0.66, sz * 0.48, sz * 0.20, col);
        }
        SettingsPage::Disks => {
            // Drive enclosure + status LED
            canvas.stroke_rounded_rect(x + 1.0, y + sz * 0.20, sz - 2.0, sz * 0.60, 2.0, t, col);
            canvas.fill_rect(x + 2.0, y + sz * 0.56, sz - 4.0, t, col);
            canvas.fill_rect(x + sz * 0.68, y + sz * 0.66, t * 1.4, t * 1.2, col);
        }
        SettingsPage::Backup => {
            // Box with an arrow into it
            let mid = x + sz * 0.5;
            canvas.fill_rect(mid - t * 0.5, y + sz * 0.08, t, sz * 0.46, col);
            for i in 0..4 {
                let d = i as f32 * sz * 0.05;
                canvas.fill_rect(mid - d - t * 0.5, y + sz * 0.54 - d, 2.0 * d + t, t, col);
            }
            canvas.fill_rect(x + sz * 0.12, y + sz * 0.56, t, sz * 0.32, col);
            canvas.fill_rect(x + sz * 0.88 - t, y + sz * 0.56, t, sz * 0.32, col);
            canvas.fill_rect(x + sz * 0.12, y + sz * 0.88 - t, sz * 0.76, t, col);
        }
        SettingsPage::Users => {
            // Head + shoulders
            let hd = sz * 0.36;
            canvas.stroke_rounded_rect(
                x + (sz - hd) * 0.5,
                y + sz * 0.10,
                hd,
                hd,
                hd * 0.5,
                t,
                col,
            );
            canvas.stroke_rounded_rect(
                x + sz * 0.14,
                y + sz * 0.56,
                sz * 0.72,
                sz * 0.40,
                sz * 0.20,
                t,
                col,
            );
        }
        SettingsPage::System => {
            // Minimalist sliders/gear mark (3 horizontal lines with ticks)
            for (i, pos) in [0.30f32, 0.65, 0.42].iter().enumerate() {
                let ly = y + sz * (0.24 + i as f32 * 0.24);
                canvas.fill_rect(x + sz * 0.12, ly, sz * 0.76, t, col);
                canvas.fill_rounded_rect(x + sz * pos - t, ly - t, t * 2.4, t * 3.0, 1.0, col);
            }
        }
        SettingsPage::Welcome => {
            // Minimalist sparkle / compass star
            let cx = x + sz * 0.5;
            let cy = y + sz * 0.5;
            canvas.fill_rect(cx - t * 0.5, y + sz * 0.14, t, sz * 0.72, col);
            canvas.fill_rect(x + sz * 0.14, cy - t * 0.5, sz * 0.72, t, col);
            canvas.fill_rounded_rect(cx - t * 1.4, cy - t * 1.4, t * 2.8, t * 2.8, t, col);
        }
    }
}
