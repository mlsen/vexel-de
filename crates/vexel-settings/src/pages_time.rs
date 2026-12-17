use vexel_protocol::sys::datetime::{DateTimeSnapshot, POPULAR_TIMEZONES};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::{ActionBtnStyle, DropdownId, DropdownItem};
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeTextField {
    ManualTime,
    NtpServer,
    #[allow(dead_code)]
    TzFilter,
}

#[derive(Debug, Clone, Default)]
pub struct TimePageState {
    pub snapshot: DateTimeSnapshot,
    pub loading: bool,
    pub manual_input: String,
    pub ntp_server_input: String,
    pub ntp_input_synced: bool,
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
            canvas,
            &title,
            x.round() as i32,
            y.round() as i32,
            (w - 140.0 * s).max(120.0 * s).round() as i32,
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
        let ref_hit = SettingsHit::TimeRefresh;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 128.0 * s,
            y,
            128.0 * s,
            28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&ref_hit),
            ref_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_ok,
            c_ok,
            ui_font,
        );

        // Live Clock Hero Readout (flat Design B hairline strip) — ticks every second via
        // tzset() + localtime_r() so it stays live without spawning timedatectl every second.
        let mut cy = y + 40.0 * s;
        let clock_str = live_local_clock_string().unwrap_or_else(|| {
            if snap.local_time_str.is_empty() {
                "...".to_string()
            } else {
                snap.local_time_str.clone()
            }
        });
        let clock_h = (28.0 * s).round();
        let clip_y0 = cy.round().max(self.content_clip_top);
        let clip_y1 = (cy.round() + clock_h).min(self.content_clip_bottom);
        if clip_y1 > clip_y0 {
            self.clock_rect = Some((
                x.round() as i32,
                clip_y0.floor() as i32,
                w.round() as i32,
                (clip_y1 - clip_y0).ceil() as i32,
            ));
        }
        text.draw_text(
            canvas,
            &clock_str,
            x.round() as i32,
            cy.round() as i32,
            w.round() as i32,
            clock_h as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 20.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
            },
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
            canvas,
            &tz_badge,
            x.round() as i32,
            (cy + 30.0 * s).round() as i32,
            w.round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.2 * s,
                bold: false,
                color: if snap.ntp_synced { c_ok } else { c_muted },
                align: TextAlign::Left,
            },
        );
        cy += 62.0 * s;

        // Section: Time Synchronization & Timezone
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.time.title"),
            ui_font,
            c_accent,
            c_border,
        );

        // Row 1: NTP Automatic Time Switch
        let ntp_raw = vexel_i18n::t("settings.time.ntp_on");
        let ntp_title = ntp_raw.split(':').next().unwrap_or(&ntp_raw).trim();
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            ntp_title,
            Some(&vexel_i18n::t(if ntp_unavailable(snap) {
                "settings.time.ntp_unavailable"
            } else {
                "settings.time.ntp_desc"
            })),
            snap.ntp_enabled,
            SettingsHit::TimeToggleNtp,
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_muted,
            ui_font,
        );

        // Row 1b: Custom NTP Server (shown when NTP is enabled)
        if snap.ntp_enabled {
            let row_h = 56.0 * s;
            let apply_w = 112.0 * s;
            let field_w = (w * 0.36).clamp(180.0 * s, 260.0 * s);
            let apply_x = x + w - apply_w;
            let field_x = apply_x - 8.0 * s - field_w;
            let fy = cy + (row_h - 28.0 * s) * 0.5;

            let active_srv = if !snap.ntp_server.is_empty() {
                snap.ntp_server.as_str()
            } else if !snap.custom_ntp_servers.is_empty() {
                snap.custom_ntp_servers.as_str()
            } else {
                "System"
            };
            let ntp_srv_desc =
                vexel_i18n::tf("settings.time.ntp_server_desc", &[("active", active_srv)]);
            self.draw_row_info(
                canvas,
                text,
                s,
                x,
                cy,
                (field_x - x - 14.0 * s).max(80.0 * s),
                row_h,
                &vexel_i18n::t("settings.time.ntp_server_hdr"),
                Some(&ntp_srv_desc),
                ui_font,
                c_text,
                c_muted,
            );
            let focused = ts.focused_field == Some(TimeTextField::NtpServer);
            let shown = if ts.ntp_server_input.is_empty() {
                vexel_i18n::t("settings.time.ntp_server_placeholder")
            } else if focused {
                format!("{}|", ts.ntp_server_input)
            } else {
                ts.ntp_server_input.clone()
            };
            self.draw_inline_field(
                canvas,
                text,
                s,
                field_x,
                fy,
                field_w,
                28.0 * s,
                &shown,
                ts.ntp_server_input.is_empty(),
                focused,
                c_bg,
                c_border,
                c_accent,
                c_text,
                c_muted,
                mono_font,
                SettingsHit::TimeFocusField(TimeTextField::NtpServer),
            );
            let set_hit = SettingsHit::TimeSetNtpServer;
            self.draw_action_btn(
                canvas,
                text,
                s,
                apply_x,
                fy,
                apply_w,
                28.0 * s,
                &vexel_i18n::t("settings.time.ntp_server_apply"),
                ActionBtnStyle::Primary,
                st.hovered == Some(&set_hit),
                set_hit,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_ok,
                ui_font,
            );
            cy += row_h;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        }

        // Optional Row: Manual time input (when NTP is OFF)
        if !snap.ntp_enabled {
            let row_h = 54.0 * s;
            let apply_w = 122.0 * s;
            let field_w = 186.0 * s;
            let apply_x = x + w - apply_w;
            let field_x = apply_x - 8.0 * s - field_w;
            let fy = cy + (row_h - 28.0 * s) * 0.5;

            let manual_raw = vexel_i18n::t("settings.time.manual_hdr");
            let (manual_title, manual_sub) = match manual_raw.split_once('(') {
                Some((head, tail)) => (
                    head.trim().trim_end_matches(':'),
                    Some(tail.trim_end_matches([':', ')']).trim()),
                ),
                None => (manual_raw.trim().trim_end_matches(':'), None),
            };
            self.draw_row_info(
                canvas,
                text,
                s,
                x,
                cy,
                (field_x - x - 14.0 * s).max(80.0 * s),
                row_h,
                manual_title,
                manual_sub,
                ui_font,
                c_text,
                c_muted,
            );
            let focused = ts.focused_field == Some(TimeTextField::ManualTime);
            let shown = if ts.manual_input.is_empty() {
                "2026-12-13 14:30".to_string()
            } else if focused {
                format!("{}|", ts.manual_input)
            } else {
                ts.manual_input.clone()
            };
            self.draw_inline_field(
                canvas,
                text,
                s,
                field_x,
                fy,
                field_w,
                28.0 * s,
                &shown,
                ts.manual_input.is_empty(),
                focused,
                c_bg,
                c_border,
                c_accent,
                c_text,
                c_muted,
                mono_font,
                SettingsHit::TimeFocusField(TimeTextField::ManualTime),
            );
            let set_hit = SettingsHit::TimeSetManual;
            self.draw_action_btn(
                canvas,
                text,
                s,
                apply_x,
                fy,
                apply_w,
                28.0 * s,
                &vexel_i18n::t("settings.time.apply_time"),
                ActionBtnStyle::Primary,
                st.hovered == Some(&set_hit),
                set_hit,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_ok,
                ui_font,
            );
            cy += row_h;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        }

        // Row 2: Timezone Searchable Dropdown (Popular + ALL system timezones!)
        let row_h = 54.0 * s;
        let mut tz_items: Vec<DropdownItem> =
            Vec::with_capacity(POPULAR_TIMEZONES.len() + snap.timezones.len());
        for &tz in POPULAR_TIMEZONES {
            tz_items.push(DropdownItem {
                label: tz.to_string(),
                sub: None,
                selected: snap.timezone == tz,
                hit: SettingsHit::TimeSetTimezone(tz.to_string()),
            });
        }
        for tz in &snap.timezones {
            if !POPULAR_TIMEZONES.contains(&tz.as_str()) {
                tz_items.push(DropdownItem {
                    label: tz.clone(),
                    sub: None,
                    selected: snap.timezone == *tz,
                    hit: SettingsHit::TimeSetTimezone(tz.clone()),
                });
            }
        }
        let dd_w = 240.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;
        let dd_y = cy + (row_h - dd_h) * 0.5;
        let tz_dd_hit = SettingsHit::ToggleDropdown(DropdownId::Timezone);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            dd_y,
            dd_w,
            dd_h,
            DropdownId::Timezone,
            if snap.timezone.is_empty() {
                "UTC"
            } else {
                &snap.timezone
            },
            st.open_dropdown == Some(DropdownId::Timezone),
            st.hovered == Some(&tz_dd_hit),
            true,
            tz_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            mono_font,
        );
        let tz_hdr = vexel_i18n::tf("settings.time.tz_hdr", &[("tz", &snap.timezone)]);
        let tz_title = tz_hdr
            .split('(')
            .next()
            .unwrap_or(&tz_hdr)
            .split('·')
            .next()
            .unwrap_or(&tz_hdr)
            .trim();
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (dd_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            tz_title,
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
    }
}

/// Formats the current system local wall clock in the active locale (date + time with
/// seconds + zone abbreviation), refreshing glibc's timezone cache via `tzset()` so live
/// timezone changes appear immediately.
fn live_local_clock_string() -> Option<String> {
    extern "C" {
        fn tzset();
    }
    unsafe {
        tzset();
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        let tz_abbr = if !tm.tm_zone.is_null() {
            std::ffi::CStr::from_ptr(tm.tm_zone)
                .to_str()
                .ok()
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let date = vexel_i18n::format_date(
            tm.tm_year + 1900,
            (tm.tm_mon + 1).clamp(1, 12) as u32,
            tm.tm_mday.clamp(1, 31) as u32,
        );
        let time = time_with_seconds(
            tm.tm_hour.clamp(0, 23) as u32,
            tm.tm_min.clamp(0, 59) as u32,
            tm.tm_sec.clamp(0, 60) as u32,
        );
        let base = format!("{date} {time}");
        Some(match tz_abbr {
            Some(abbr) => format!("{base} ({abbr})"),
            None => base,
        })
    }
}

/// `vexel_i18n::format_time` (24 h or 12 h with AM/PM per locale) extended by `:SS`.
fn time_with_seconds(hour: u32, minute: u32, second: u32) -> String {
    let mut t = vexel_i18n::format_time(hour, minute);
    let mm = format!(":{minute:02}");
    if let Some(pos) = t.find(&mm) {
        t.insert_str(pos + mm.len(), &format!(":{second:02}"));
    }
    t
}

/// NTP cannot be switched on: timedated runs but knows no NTP service (e.g. timesyncd disabled).
pub(crate) fn ntp_unavailable(snap: &DateTimeSnapshot) -> bool {
    snap.timedatectl_available && !snap.can_ntp && !snap.ntp_enabled
}
