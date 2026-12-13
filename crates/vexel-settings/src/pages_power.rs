use vexel_protocol::sys::power::{PowerProfile, PowerSnapshot};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct PowerPageState {
    pub snapshot: PowerSnapshot,
    pub loading: bool,
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_power(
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
        c_warn: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let snap = &st.power.snapshot;

        let title = vexel_i18n::t("settings.power.title");
        text.draw_text(
            canvas, &title, x as i32, y as i32, (w - 150.0 * s).max(120.0 * s) as i32, (26.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 18.0 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let ref_hit = SettingsHit::PowerRefresh;
        let ref_lbl = vexel_i18n::t("settings.displays.refresh");
        self.draw_pill_btn(
            canvas, text, s, x + w - 134.0 * s, y, 134.0 * s, 28.0 * s, &ref_lbl,
            false, st.hovered == Some(&ref_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, ref_hit,
        );

        let mut cy = y + 40.0 * s;

        // Card 1: Power Profiles
        let c1_h = 128.0 * s;
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas, &vexel_i18n::t("settings.power.profiles_hdr"),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        text.draw_text(
            canvas, &vexel_i18n::t("settings.power.profiles_desc"),
            (x + 14.0 * s) as i32, (cy + 32.0 * s) as i32, (w - 28.0 * s) as i32, (16.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 11.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
        );

        if snap.profiles_available {
            let profs = [
                (PowerProfile::PowerSaver, vexel_i18n::t("settings.power.prof_saver"), vexel_i18n::t("settings.power.prof_saver_sub")),
                (PowerProfile::Balanced, vexel_i18n::t("settings.power.prof_balanced"), vexel_i18n::t("settings.power.prof_balanced_sub")),
                (PowerProfile::Performance, vexel_i18n::t("settings.power.prof_perf"), vexel_i18n::t("settings.power.prof_perf_sub")),
            ];
            let gap = 10.0 * s;
            let cw = ((w - 28.0 * s - gap * 2.0) / 3.0).max(120.0 * s);
            let ch = 58.0 * s;
            for (i, (prof, lbl, sub)) in profs.into_iter().enumerate() {
                let px = x + 14.0 * s + (i as f32) * (cw + gap);
                let py = cy + 56.0 * s;
                let active = snap.active_profile == Some(prof);
                let hit = SettingsHit::PowerSetProfile(prof);
                let hov = st.hovered == Some(&hit);
                canvas.fill_rounded_rect(
                    px, py, cw, ch, 7.0 * s,
                    if active { c_accent.with_alpha(48) } else if hov { c_bg } else { c_bg.with_alpha(120) },
                );
                canvas.stroke_rounded_rect(
                    px, py, cw, ch, 7.0 * s, if active { 1.5 } else { 1.0 },
                    if active { c_accent } else { c_border },
                );
                text.draw_text(
                    canvas, &lbl, (px + 10.0 * s) as i32, (py + 8.0 * s) as i32, (cw - 20.0 * s) as i32, (20.0 * s) as i32,
                    TextStyle { font_family: ui_font, size: 12.5 * s, bold: true, color: if active { c_accent } else { c_text }, align: TextAlign::Left, ..Default::default() },
                );
                text.draw_text_ellipsized(
                    canvas, &sub, (px + 10.0 * s) as i32, (py + 30.0 * s) as i32, (cw - 20.0 * s) as i32, (18.0 * s) as i32,
                    TextStyle { font_family: ui_font, size: 10.5 * s, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
                );
                self.push_hit(px, py, cw, ch, hit);
            }
        } else {
            text.draw_text(
                canvas, &vexel_i18n::t("settings.power.profiles_unavailable"),
                (x + 14.0 * s) as i32, (cy + 66.0 * s) as i32, (w - 28.0 * s) as i32, (24.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Battery Details & Charge Limit (if laptop batteries detected)
        if !snap.batteries.is_empty() {
            let mut c2_h = 44.0 * s;
            for b in &snap.batteries {
                c2_h += if b.supports_charge_limit { 108.0 * s } else { 68.0 * s };
            }
            canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);

            let bat_hdr = if snap.on_ac {
                vexel_i18n::t("settings.power.battery_hdr_ac")
            } else {
                vexel_i18n::t("settings.power.battery_hdr_bat")
            };
            text.draw_text(
                canvas, &bat_hdr,
                (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
            );

            let mut by = cy + 38.0 * s;
            for bat in &snap.batteries {
                let bh = if bat.supports_charge_limit { 98.0 * s } else { 58.0 * s };
                canvas.fill_rounded_rect(x + 12.0 * s, by, w - 24.0 * s, bh, 6.0 * s, c_bg.with_alpha(140));
                canvas.stroke_rounded_rect(x + 12.0 * s, by, w - 24.0 * s, bh, 6.0 * s, 1.0, c_border);

                let mut info = vec![format!("{}: {}% ({})", bat.name, bat.percent, bat.status)];
                if let Some(w_now) = bat.power_watts {
                    if w_now > 0.1 {
                        info.push(format!("{:.1} W", w_now));
                    }
                }
                if let Some(health) = bat.health_pct {
                    info.push(vexel_i18n::tf("settings.power.health_fmt", &[("pct", &health.to_string())]));
                }
                if let Some(cycles) = bat.cycle_count {
                    info.push(vexel_i18n::tf("settings.power.cycles_fmt", &[("n", &cycles.to_string())]));
                }
                text.draw_text_ellipsized(
                    canvas, &info.join("  ·  "),
                    (x + 22.0 * s) as i32, (by + 8.0 * s) as i32, (w - 44.0 * s) as i32, (20.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 11.5 * s, bold: true, color: c_text, align: TextAlign::Left },
                );

                // Battery bar
                let bar_w = w - 44.0 * s;
                canvas.fill_rounded_rect(x + 22.0 * s, by + 34.0 * s, bar_w, 8.0 * s, 4.0 * s, c_border.with_alpha(120));
                let fill_w = (bar_w * (bat.percent as f32 / 100.0)).max(6.0 * s);
                let fill_col = if bat.percent <= 20 { c_warn } else { c_ok };
                canvas.fill_rounded_rect(x + 22.0 * s, by + 34.0 * s, fill_w, 8.0 * s, 4.0 * s, fill_col);

                if bat.supports_charge_limit {
                    let lim_lbl = vexel_i18n::t("settings.power.charge_limit");
                    text.draw_text(
                        canvas, &lim_lbl,
                        (x + 22.0 * s) as i32, (by + 56.0 * s) as i32, (210.0 * s) as i32, (26.0 * s) as i32,
                        TextStyle { font_family: ui_font, size: 11.5 * s, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
                    );
                    let mut lx = x + 236.0 * s;
                    for pct in [80u8, 90, 100] {
                        let hit = SettingsHit::PowerSetChargeLimit(bat.name.clone(), pct);
                        let active = bat.charge_limit_pct == Some(pct);
                        self.draw_pill_btn(
                            canvas, text, s, lx, by + 56.0 * s, 58.0 * s, 26.0 * s, &format!("{pct}%"),
                            active, st.hovered == Some(&hit), c_surface, c_border, c_accent,
                            c_accent_txt, c_text, mono_font, hit,
                        );
                        lx += 64.0 * s;
                    }
                }
                by += bh + 10.0 * s;
            }
            self.track_bottom(cy + c2_h);
            cy += c2_h + 14.0 * s;
        }

        // Card 3: Idle Auto-Lock & Auto-Suspend + Sleep button
        let c3_h = 194.0 * s;
        canvas.fill_rounded_rect(x, cy, w, c3_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c3_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas, &vexel_i18n::t("settings.power.idle_hdr"),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 170.0 * s).max(120.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let susp_hit = SettingsHit::PowerSuspendNow;
        self.draw_pill_btn(
            canvas, text, s, x + w - 150.0 * s, cy + 10.0 * s, 136.0 * s, 26.0 * s,
            &vexel_i18n::t("settings.power.suspend_now"),
            false, st.hovered == Some(&susp_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, susp_hit,
        );
        text.draw_text(
            canvas, &vexel_i18n::t("settings.power.idle_desc"),
            (x + 14.0 * s) as i32, (cy + 34.0 * s) as i32, (w - 28.0 * s) as i32, (16.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 11.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
        );

        let cur_lock = st.config.idle_lock_secs.unwrap_or(0);
        text.draw_text(
            canvas, &vexel_i18n::t("settings.power.auto_lock_lbl"),
            (x + 14.0 * s) as i32, (cy + 62.0 * s) as i32, (w - 28.0 * s) as i32, (18.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 12.0 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut lx = x + 14.0 * s;
        for secs in [0u64, 180, 300, 600, 900, 1800] {
            let lbl = if secs == 0 {
                vexel_i18n::t("settings.system.idle_off")
            } else {
                vexel_i18n::tf("settings.system.idle_min_fmt", &[("mins", &(secs / 60).to_string())])
            };
            let hit = SettingsHit::SetIdleLock(secs);
            self.draw_pill_btn(
                canvas, text, s, lx, cy + 84.0 * s, 68.0 * s, 26.0 * s, &lbl,
                cur_lock == secs, st.hovered == Some(&hit), c_surface, c_border, c_accent,
                c_accent_txt, c_text, ui_font, hit,
            );
            lx += 74.0 * s;
        }

        let cur_susp = st.config.idle_suspend_secs.unwrap_or(0);
        text.draw_text(
            canvas, &vexel_i18n::t("settings.power.auto_suspend_lbl"),
            (x + 14.0 * s) as i32, (cy + 122.0 * s) as i32, (w - 28.0 * s) as i32, (18.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 12.0 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut sx = x + 14.0 * s;
        for secs in [0u64, 600, 900, 1800, 3600] {
            let lbl = if secs == 0 {
                vexel_i18n::t("settings.system.idle_off")
            } else {
                vexel_i18n::tf("settings.system.idle_min_fmt", &[("mins", &(secs / 60).to_string())])
            };
            let hit = SettingsHit::SetIdleSuspend(secs);
            self.draw_pill_btn(
                canvas, text, s, sx, cy + 144.0 * s, 68.0 * s, 26.0 * s, &lbl,
                cur_susp == secs, st.hovered == Some(&hit), c_surface, c_border, c_accent,
                c_accent_txt, c_text, ui_font, hit,
            );
            sx += 74.0 * s;
        }
        self.track_bottom(cy + c3_h);
    }
}
