use vexel_protocol::sys::datetime::{DateTimeSnapshot, POPULAR_TIMEZONES};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeTextField {
    ManualTime,
    TzFilter,
}

#[derive(Debug, Clone, Default)]
pub struct TimePageState {
    pub snapshot: DateTimeSnapshot,
    pub loading: bool,
    pub manual_input: String,
    pub tz_filter: String,
    pub focused_field: Option<TimeTextField>,
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_datetime(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let ts = st.time;
        let snap = &ts.snapshot;

        let title = vexel_i18n::t("settings.time.title");
        text.draw_text(
            canvas, &title, x as i32, y as i32, (w - 150.0 * s).max(120.0 * s) as i32, (26.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 18.0 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let ref_hit = SettingsHit::TimeRefresh;
        self.draw_pill_btn(
            canvas, text, s, x + w - 134.0 * s, y, 134.0 * s, 28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            false, st.hovered == Some(&ref_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, ref_hit,
        );

        let mut cy = y + 40.0 * s;

        // Card 1: Live Clock & NTP Toggle
        let c1_h = if snap.ntp_enabled { 126.0 * s } else { 196.0 * s };
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);

        let clock_str = if snap.local_time_str.is_empty() {
            "...".to_string()
        } else {
            snap.local_time_str.clone()
        };
        text.draw_text(
            canvas, &clock_str,
            (x + 14.0 * s) as i32, (cy + 14.0 * s) as i32, (w - 220.0 * s).max(120.0 * s) as i32, (26.0 * s) as i32,
            TextStyle { font_family: mono_font, monospace: true, size: 17.0 * s, bold: true, color: c_text, align: TextAlign::Left },
        );
        let tz_badge = format!(
            "{}  ·  {}",
            snap.timezone,
            if snap.ntp_synced {
                vexel_i18n::t("settings.time.ntp_synced")
            } else if snap.ntp_enabled {
                vexel_i18n::t("settings.time.ntp_syncing")
            } else {
                vexel_i18n::t("settings.time.manual_mode")
            }
        );
        text.draw_text(
            canvas, &tz_badge,
            (x + 14.0 * s) as i32, (cy + 42.0 * s) as i32, (w - 28.0 * s) as i32, (18.0 * s) as i32,
            TextStyle { font_family: mono_font, monospace: true, size: 11.0 * s, color: if snap.ntp_synced { c_ok } else { c_text_sec }, align: TextAlign::Left, ..Default::default() },
        );

        let ntp_hit = SettingsHit::TimeToggleNtp;
        let ntp_lbl = if snap.ntp_enabled {
            vexel_i18n::t("settings.time.ntp_on")
        } else {
            vexel_i18n::t("settings.time.ntp_off")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 210.0 * s, cy + 14.0 * s, 196.0 * s, 28.0 * s, &ntp_lbl,
            snap.ntp_enabled, st.hovered == Some(&ntp_hit), c_surface, c_border, c_accent,
            c_accent_txt, c_text, ui_font, ntp_hit,
        );

        text.draw_text(
            canvas, &vexel_i18n::t("settings.time.ntp_desc"),
            (x + 14.0 * s) as i32, (cy + 70.0 * s) as i32, (w - 28.0 * s) as i32, (36.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 11.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
        );

        if !snap.ntp_enabled {
            text.draw_text(
                canvas, &vexel_i18n::t("settings.time.manual_hdr"),
                (x + 14.0 * s) as i32, (cy + 114.0 * s) as i32, (w - 28.0 * s) as i32, (18.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
            );
            let field_w = (w - 170.0 * s).max(160.0 * s);
            let focused = ts.focused_field == Some(TimeTextField::ManualTime);
            let shown = if ts.manual_input.is_empty() {
                "2026-12-13 14:30".to_string()
            } else if focused {
                format!("{}|", ts.manual_input)
            } else {
                ts.manual_input.clone()
            };
            self.draw_inline_field(
                canvas, text, s, x + 14.0 * s, cy + 138.0 * s, field_w, 32.0 * s,
                &shown, ts.manual_input.is_empty(), focused, c_bg, c_border, c_accent,
                c_text, c_muted, mono_font, SettingsHit::TimeFocusField(TimeTextField::ManualTime),
            );
            let set_hit = SettingsHit::TimeSetManual;
            self.draw_pill_btn(
                canvas, text, s, x + 22.0 * s + field_w, cy + 138.0 * s, 128.0 * s, 32.0 * s,
                &vexel_i18n::t("settings.time.apply_time"),
                true, st.hovered == Some(&set_hit), c_surface, c_border, c_accent, c_accent_txt,
                c_text, ui_font, set_hit,
            );
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Timezone Selection (Presets + Searchable List)
        let q = ts.tz_filter.trim().to_ascii_lowercase();
        let filtered: Vec<&str> = if q.is_empty() {
            POPULAR_TIMEZONES.to_vec()
        } else {
            snap.timezones
                .iter()
                .map(String::as_str)
                .filter(|z| z.to_ascii_lowercase().contains(&q))
                .take(14)
                .collect()
        };
        let list_rows = filtered.len().max(1);
        let c2_h = (94.0 + list_rows as f32 * 34.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas, &vexel_i18n::tf("settings.time.tz_hdr", &[("tz", &snap.timezone)]),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );

        let f_focused = ts.focused_field == Some(TimeTextField::TzFilter);
        let f_shown = if ts.tz_filter.is_empty() {
            vexel_i18n::t("settings.time.tz_search_placeholder")
        } else if f_focused {
            format!("{}|", ts.tz_filter)
        } else {
            ts.tz_filter.clone()
        };
        self.draw_inline_field(
            canvas, text, s, x + 14.0 * s, cy + 40.0 * s, w - 28.0 * s, 30.0 * s,
            &f_shown, ts.tz_filter.is_empty(), f_focused, c_bg, c_border, c_accent,
            c_text, c_muted, ui_font, SettingsHit::TimeFocusField(TimeTextField::TzFilter),
        );

        let mut ty = cy + 80.0 * s;
        if filtered.is_empty() {
            text.draw_text(
                canvas, &vexel_i18n::t("settings.time.tz_no_match"),
                (x + 14.0 * s) as i32, (ty + 4.0 * s) as i32, (w - 28.0 * s) as i32, (22.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
        } else {
            for tz in filtered {
                let rh = 28.0 * s;
                let active = snap.timezone == tz;
                let hit = SettingsHit::TimeSetTimezone(tz.to_string());
                let hov = st.hovered == Some(&hit);
                canvas.fill_rounded_rect(
                    x + 14.0 * s, ty, w - 28.0 * s, rh, 6.0 * s,
                    if active { c_accent.with_alpha(40) } else if hov { c_bg } else { c_bg.with_alpha(110) },
                );
                canvas.stroke_rounded_rect(
                    x + 14.0 * s, ty, w - 28.0 * s, rh, 6.0 * s, 1.0,
                    if active { c_accent } else { c_border },
                );
                text.draw_text(
                    canvas, tz,
                    (x + 24.0 * s) as i32, ty as i32, (w - 120.0 * s) as i32, rh as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 11.5 * s, bold: active, color: if active { c_text } else { c_text_sec }, align: TextAlign::Left },
                );
                if active {
                    text.draw_text(
                        canvas, &vexel_i18n::t("settings.audio.active"),
                        (x + w - 96.0 * s) as i32, ty as i32, (74.0 * s) as i32, rh as i32,
                        TextStyle { font_family: ui_font, size: 10.5 * s, bold: true, color: c_ok, align: TextAlign::Right, ..Default::default() },
                    );
                }
                self.push_hit(x + 14.0 * s, ty, w - 28.0 * s, rh, hit);
                ty += 34.0 * s;
            }
        }
        self.track_bottom(cy + c2_h);
    }
}
