use vexel_protocol::sys::power::{PowerProfile, PowerSnapshot};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::{ActionBtnStyle, DropdownId, DropdownItem};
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
        text.draw_text_ellipsized(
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
        let ref_hit = SettingsHit::PowerRefresh;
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
            c_warn,
            ui_font,
        );

        let mut cy = y + 42.0 * s;

        // Section 1: Power Profiles -> Design B flat Radio Cards
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.power.profiles_hdr"),
            ui_font,
            c_accent,
            c_border,
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.power.profiles_desc"),
            x.round() as i32,
            (cy + 6.0 * s).round() as i32,
            w.round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += 30.0 * s;

        if snap.profiles_available {
            let profs = [
                (
                    PowerProfile::PowerSaver,
                    vexel_i18n::t("settings.power.prof_saver"),
                    vexel_i18n::t("settings.power.prof_saver_sub"),
                ),
                (
                    PowerProfile::Balanced,
                    vexel_i18n::t("settings.power.prof_balanced"),
                    vexel_i18n::t("settings.power.prof_balanced_sub"),
                ),
                (
                    PowerProfile::Performance,
                    vexel_i18n::t("settings.power.prof_perf"),
                    vexel_i18n::t("settings.power.prof_perf_sub"),
                ),
            ];
            let gap = 10.0 * s;
            let cw = ((w - gap * 2.0) / 3.0).max(120.0 * s);
            let ch = 60.0 * s;
            for (i, (prof, lbl, sub)) in profs.into_iter().enumerate() {
                let px = x + (i as f32) * (cw + gap);
                let active = snap.active_profile == Some(prof);
                let hit = SettingsHit::PowerSetProfile(prof);
                self.draw_radio_card(
                    canvas,
                    text,
                    s,
                    px,
                    cy,
                    cw,
                    ch,
                    &lbl,
                    &sub,
                    active,
                    st.hovered == Some(&hit),
                    hit,
                    c_surface,
                    c_border,
                    c_accent,
                    c_text,
                    c_muted,
                    ui_font,
                );
            }
            cy += ch + 20.0 * s;
        } else {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.power.profiles_unavailable"),
                x.round() as i32,
                cy.round() as i32,
                w.round() as i32,
                (24.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += 34.0 * s;
        }

        // Section 2: Batteries (if present)
        if !snap.batteries.is_empty() {
            let bat_hdr = if snap.on_ac {
                vexel_i18n::t("settings.power.battery_hdr_ac")
            } else {
                vexel_i18n::t("settings.power.battery_hdr_bat")
            };
            cy = self.draw_section_header(
                canvas, text, s, x, cy, w, &bat_hdr, ui_font, c_accent, c_border,
            );

            for bat in &snap.batteries {
                let mut info = vec![format!(
                    "{}: {}% ({})",
                    bat.name,
                    bat.percent,
                    vexel_protocol::sys::power::battery_status_label(&bat.status)
                )];
                if let Some(w_now) = bat.power_watts {
                    if w_now > 0.1 {
                        info.push(format!("{:.1} W", w_now));
                    }
                }
                if let Some(health) = bat.health_pct {
                    info.push(vexel_i18n::tf(
                        "settings.power.health_fmt",
                        &[("pct", &health.to_string())],
                    ));
                }
                if let Some(cycles) = bat.cycle_count {
                    info.push(vexel_i18n::tf(
                        "settings.power.cycles_fmt",
                        &[("n", &cycles.to_string())],
                    ));
                }
                text.draw_text_ellipsized(
                    canvas,
                    &info.join("  ·  "),
                    x.round() as i32,
                    (cy + 10.0 * s).round() as i32,
                    w.round() as i32,
                    (20.0 * s).round() as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.5 * s,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                    },
                );
                let bar_y = cy + 36.0 * s;
                canvas.fill_rounded_rect(x, bar_y, w, 6.0 * s, 3.0 * s, c_border.with_alpha(130));
                let fill_w = (w * (bat.percent as f32 / 100.0)).max(6.0 * s);
                let fill_col = if bat.percent <= 20 { c_warn } else { c_ok };
                canvas.fill_rounded_rect(x, bar_y, fill_w, 6.0 * s, 3.0 * s, fill_col);
                cy = bar_y + 16.0 * s;

                if bat.supports_charge_limit {
                    let rh = 46.0 * s;
                    let lim_items = [
                        (
                            "80%",
                            bat.charge_limit_pct == Some(80),
                            SettingsHit::PowerSetChargeLimit(bat.name.clone(), 80),
                        ),
                        (
                            "90%",
                            bat.charge_limit_pct == Some(90),
                            SettingsHit::PowerSetChargeLimit(bat.name.clone(), 90),
                        ),
                        (
                            "100%",
                            bat.charge_limit_pct == Some(100),
                            SettingsHit::PowerSetChargeLimit(bat.name.clone(), 100),
                        ),
                    ];
                    let tabs_left = self.draw_underline_tabs(
                        canvas,
                        text,
                        s,
                        x + w,
                        cy,
                        rh,
                        &lim_items,
                        st.hovered,
                        c_border,
                        c_accent,
                        c_text,
                        c_text_sec,
                        c_muted,
                        mono_font,
                    );
                    self.draw_row_info(
                        canvas,
                        text,
                        s,
                        x,
                        cy,
                        (tabs_left - x - 16.0 * s).max(100.0 * s),
                        rh,
                        &vexel_i18n::t("settings.power.charge_limit"),
                        None,
                        ui_font,
                        c_text,
                        c_muted,
                    );
                    cy += rh;
                }
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
            cy += 18.0 * s;
        }

        // Section 3: Idle Auto-Lock & Auto-Suspend (Dropdowns instead of 11 pills!)
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.power.idle_hdr"),
            ui_font,
            c_accent,
            c_border,
        );

        let fmt_min = |secs: u64| {
            if secs == 0 {
                vexel_i18n::t("settings.system.idle_off")
            } else {
                vexel_i18n::tf(
                    "settings.system.idle_min_fmt",
                    &[("mins", &(secs / 60).to_string())],
                )
            }
        };

        let dd_w = 196.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;

        // Row 1: Auto-Lock Dropdown
        let row_h = 54.0 * s;
        let cur_lock = st.config.idle_lock_secs.unwrap_or(0);
        let lock_items: Vec<DropdownItem> = [0u64, 180, 300, 600, 900, 1800]
            .iter()
            .map(|&secs| DropdownItem {
                label: fmt_min(secs),
                sub: None,
                selected: cur_lock == secs,
                hit: SettingsHit::SetIdleLock(secs),
            })
            .collect();
        let lock_dd_hit = SettingsHit::ToggleDropdown(DropdownId::IdleLock);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            cy + (row_h - dd_h) * 0.5,
            dd_w,
            dd_h,
            DropdownId::IdleLock,
            &fmt_min(cur_lock),
            st.open_dropdown == Some(DropdownId::IdleLock),
            st.hovered == Some(&lock_dd_hit),
            false,
            lock_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            ui_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (dd_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("settings.power.auto_lock_lbl"),
            Some(&vexel_i18n::t("settings.power.idle_desc")),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 2: Auto-Suspend Dropdown
        let row_h = 50.0 * s;
        let cur_susp = st.config.idle_suspend_secs.unwrap_or(0);
        let susp_items: Vec<DropdownItem> = [0u64, 600, 900, 1800, 3600]
            .iter()
            .map(|&secs| DropdownItem {
                label: fmt_min(secs),
                sub: None,
                selected: cur_susp == secs,
                hit: SettingsHit::SetIdleSuspend(secs),
            })
            .collect();
        let susp_dd_hit = SettingsHit::ToggleDropdown(DropdownId::IdleSuspend);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            cy + (row_h - dd_h) * 0.5,
            dd_w,
            dd_h,
            DropdownId::IdleSuspend,
            &fmt_min(cur_susp),
            st.open_dropdown == Some(DropdownId::IdleSuspend),
            st.hovered == Some(&susp_dd_hit),
            false,
            susp_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            ui_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (dd_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("settings.power.auto_suspend_lbl"),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 3: Suspend Now Action
        let row_h = 50.0 * s;
        let btn_w = 156.0 * s;
        let susp_hit = SettingsHit::PowerSuspendNow;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - btn_w,
            cy + (row_h - 28.0 * s) * 0.5,
            btn_w,
            28.0 * s,
            &vexel_i18n::t("settings.power.suspend_now"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&susp_hit),
            susp_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_ok,
            c_warn,
            ui_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (w - btn_w - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("settings.power.suspend_now"),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
    }
}
