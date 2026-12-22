use vexel_protocol::sys::bluetooth::BluetoothSnapshot;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct BtPageState {
    pub snapshot: BluetoothSnapshot,
    pub loading: bool,
    pub loaded_once: bool,
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_bluetooth(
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
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let bt = st.bt;
        let snap = &bt.snapshot;

        let title = vexel_i18n::t("settings.bluetooth.title");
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

        let scan_hit = SettingsHit::BtScan;
        let scan_lbl = if bt.loading {
            vexel_i18n::t("settings.bluetooth.scanning")
        } else {
            vexel_i18n::t("settings.bluetooth.scan")
        };
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 120.0 * s,
            y,
            120.0 * s,
            28.0 * s,
            &scan_lbl,
            ActionBtnStyle::Secondary,
            st.hovered == Some(&scan_hit),
            scan_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_ok,
            c_err,
            ui_font,
        );

        let mut cy = y + 42.0 * s;

        if bt.loading && !bt.loaded_once {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.bluetooth.scanning"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.2 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        if !snap.available {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.bluetooth.unavailable"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.2 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        // Section 1: Adapter Switches (replaces header pills!)
        let adapter_hdr = if snap.adapter_name.is_empty() {
            vexel_i18n::t("settings.bluetooth.title")
        } else {
            vexel_i18n::tf(
                "settings.bluetooth.adapter",
                &[("name", &snap.adapter_name)],
            )
        };
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &adapter_hdr,
            ui_font,
            c_accent,
            c_border,
        );

        let pow_raw = vexel_i18n::t("settings.bluetooth.power_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            pow_raw.split(':').next().unwrap_or(&pow_raw).trim(),
            None,
            snap.powered,
            SettingsHit::BtTogglePower,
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

        let disc_raw = vexel_i18n::t("settings.bluetooth.disc_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            disc_raw.split(':').next().unwrap_or(&disc_raw).trim(),
            None,
            snap.discoverable,
            SettingsHit::BtToggleDiscoverable,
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

        if !snap.powered {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.bluetooth.disabled_hint"),
                x as i32,
                (cy + 12.0 * s) as i32,
                w as i32,
                (24.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 44.0 * s);
            return;
        }

        let paired: Vec<_> = snap
            .devices
            .iter()
            .filter(|d| d.paired || d.connected)
            .collect();
        let nearby: Vec<_> = snap
            .devices
            .iter()
            .filter(|d| !d.paired && !d.connected)
            .collect();

        // Section 2: Paired Devices
        cy += 18.0 * s;
        let p_hdr = vexel_i18n::tf(
            "settings.bluetooth.paired_hdr",
            &[("count", &paired.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &p_hdr, ui_font, c_accent, c_border,
        );

        if paired.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.bluetooth.no_paired"),
                x as i32,
                cy as i32,
                w as i32,
                rh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += rh;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        } else {
            for dev in paired {
                let rh = 52.0 * s;
                let btn_y = cy + (rh - 26.0 * s) * 0.5;
                let rm_hit = SettingsHit::BtRemove(dev.mac.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 28.0 * s,
                    btn_y,
                    28.0 * s,
                    26.0 * s,
                    "×",
                    ActionBtnStyle::Danger,
                    st.hovered == Some(&rm_hit),
                    rm_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    mono_font,
                );
                let tog_hit = SettingsHit::BtToggleConnect(dev.mac.clone(), dev.connected);
                let tog_lbl = if dev.connected {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 130.0 * s,
                    btn_y,
                    94.0 * s,
                    26.0 * s,
                    &tog_lbl,
                    if dev.connected {
                        ActionBtnStyle::Success
                    } else {
                        ActionBtnStyle::Secondary
                    },
                    st.hovered == Some(&tog_hit),
                    tog_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );
                let trust_hit = SettingsHit::BtTrust(dev.mac.clone(), !dev.trusted);
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 206.0 * s,
                    btn_y,
                    68.0 * s,
                    26.0 * s,
                    &vexel_i18n::t("settings.bluetooth.trust"),
                    if dev.trusted {
                        ActionBtnStyle::Secondary
                    } else {
                        ActionBtnStyle::Ghost
                    },
                    st.hovered == Some(&trust_hit),
                    trust_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );

                let mut meta = format!("{}  ·  {}", dev.kind_label(), dev.mac);
                if let Some(bat) = dev.battery_pct {
                    meta.push_str("  ·  ");
                    meta.push_str(&vexel_i18n::tf(
                        "sys.bluetooth.battery",
                        &[("pct", &bat.to_string())],
                    ));
                }
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (w - 220.0 * s).max(80.0 * s),
                    rh,
                    &dev.name,
                    Some(&meta),
                    ui_font,
                    if dev.connected { c_ok } else { c_text },
                    c_muted,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 3: Nearby / Discovered Devices
        cy += 18.0 * s;
        let n_hdr = vexel_i18n::tf(
            "settings.bluetooth.nearby_hdr",
            &[("count", &nearby.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &n_hdr, ui_font, c_accent, c_border,
        );
        if nearby.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.bluetooth.no_nearby"),
                x as i32,
                cy as i32,
                w as i32,
                rh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + rh);
        } else {
            for dev in nearby.into_iter().take(14) {
                let rh = 46.0 * s;
                let pair_hit = SettingsHit::BtPair(dev.mac.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 108.0 * s,
                    cy + (rh - 26.0 * s) * 0.5,
                    108.0 * s,
                    26.0 * s,
                    &vexel_i18n::t("settings.bluetooth.pair"),
                    ActionBtnStyle::Secondary,
                    st.hovered == Some(&pair_hit),
                    pair_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (w - 122.0 * s).max(80.0 * s),
                    rh,
                    &dev.name,
                    Some(&dev.mac),
                    ui_font,
                    c_text,
                    c_muted,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }
    }
}
