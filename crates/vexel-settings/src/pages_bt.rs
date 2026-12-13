use vexel_protocol::sys::bluetooth::BluetoothSnapshot;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct BtPageState {
    pub snapshot: BluetoothSnapshot,
    pub loading: bool,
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
            x as i32,
            y as i32,
            (w - 340.0 * s).max(120.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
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
        self.draw_pill_btn(
            canvas, text, s, x + w - 98.0 * s, y, 98.0 * s, 28.0 * s, &scan_lbl,
            false, st.hovered == Some(&scan_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, scan_hit,
        );

        let disc_hit = SettingsHit::BtToggleDiscoverable;
        let disc_lbl = if snap.discoverable {
            vexel_i18n::t("settings.bluetooth.disc_on")
        } else {
            vexel_i18n::t("settings.bluetooth.disc_off")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 218.0 * s, y, 112.0 * s, 28.0 * s, &disc_lbl,
            snap.discoverable, st.hovered == Some(&disc_hit), c_surface, c_border, c_accent,
            c_accent_txt, c_text, ui_font, disc_hit,
        );

        let pow_hit = SettingsHit::BtTogglePower;
        let pow_lbl = if snap.powered {
            vexel_i18n::t("settings.bluetooth.power_on")
        } else {
            vexel_i18n::t("settings.bluetooth.power_off")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 332.0 * s, y, 106.0 * s, 28.0 * s, &pow_lbl,
            snap.powered, st.hovered == Some(&pow_hit), c_surface, c_border, c_accent,
            c_accent_txt, c_text, ui_font, pow_hit,
        );

        let mut cy = y + 40.0 * s;

        if !snap.available && !bt.loading {
            let nh = 74.0 * s;
            canvas.fill_rounded_rect(x, cy, w, nh, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, nh, 8.0 * s, 1.0, c_border);
            let msg = vexel_i18n::t("settings.bluetooth.unavailable");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (cy + 24.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (24.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + nh);
            return;
        }

        if !snap.adapter_name.is_empty() {
            let sub = vexel_i18n::tf("settings.bluetooth.adapter", &[("name", &snap.adapter_name)]);
            text.draw_text(
                canvas,
                &sub,
                x as i32,
                (cy - 6.0 * s) as i32,
                w as i32,
                (18.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += 18.0 * s;
        }

        if !snap.powered {
            let nh = 74.0 * s;
            canvas.fill_rounded_rect(x, cy, w, nh, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, nh, 8.0 * s, 1.0, c_border);
            let msg = vexel_i18n::t("settings.bluetooth.disabled_hint");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (cy + 24.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (24.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + nh);
            return;
        }

        let paired: Vec<_> = snap.devices.iter().filter(|d| d.paired || d.connected).collect();
        let nearby: Vec<_> = snap.devices.iter().filter(|d| !d.paired && !d.connected).collect();

        // Card 1: Paired Devices
        let p_rows = paired.len().max(1);
        let c1_h = (44.0 + p_rows as f32 * 48.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);
        let p_hdr = vexel_i18n::tf(
            "settings.bluetooth.paired_hdr",
            &[("count", &paired.len().to_string())],
        );
        text.draw_text(
            canvas,
            &p_hdr,
            (x + 14.0 * s) as i32,
            (cy + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut dy = cy + 38.0 * s;
        if paired.is_empty() {
            let msg = vexel_i18n::t("settings.bluetooth.no_paired");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (dy + 8.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for dev in paired {
                let rh = 40.0 * s;
                canvas.fill_rounded_rect(
                    x + 12.0 * s,
                    dy,
                    w - 24.0 * s,
                    rh,
                    6.0 * s,
                    if dev.connected { c_accent.with_alpha(30) } else { c_bg.with_alpha(130) },
                );
                canvas.stroke_rounded_rect(
                    x + 12.0 * s,
                    dy,
                    w - 24.0 * s,
                    rh,
                    6.0 * s,
                    1.0,
                    if dev.connected { c_ok.with_alpha(140) } else { c_border },
                );
                // Type badge
                canvas.fill_rounded_rect(
                    x + 20.0 * s,
                    dy + 9.0 * s,
                    48.0 * s,
                    22.0 * s,
                    4.0 * s,
                    if dev.connected { c_ok.with_alpha(45) } else { c_surface },
                );
                text.draw_text(
                    canvas,
                    dev.kind_badge(),
                    (x + 20.0 * s) as i32,
                    (dy + 9.0 * s) as i32,
                    (48.0 * s) as i32,
                    (22.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 9.5 * s,
                        bold: true,
                        color: if dev.connected { c_ok } else { c_text_sec },
                        align: TextAlign::Center,
                    },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &dev.name,
                    (x + 76.0 * s) as i32,
                    (dy + 3.0 * s) as i32,
                    (w - 310.0 * s).max(80.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        bold: dev.connected,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let meta = if let Some(bat) = dev.battery_pct {
                    format!("{}  ·  BAT {}%", dev.mac, bat)
                } else {
                    dev.mac.clone()
                };
                text.draw_text_ellipsized(
                    canvas,
                    &meta,
                    (x + 76.0 * s) as i32,
                    (dy + 20.0 * s) as i32,
                    (w - 310.0 * s).max(80.0 * s) as i32,
                    (16.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.0 * s,
                        color: if dev.connected { c_ok } else { c_muted },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );

                let trust_hit = SettingsHit::BtTrust(dev.mac.clone(), !dev.trusted);
                self.draw_pill_btn(
                    canvas, text, s, x + w - 224.0 * s, dy + 7.0 * s, 68.0 * s, 26.0 * s,
                    &vexel_i18n::t("settings.bluetooth.trust"),
                    dev.trusted, st.hovered == Some(&trust_hit), c_surface, c_border, c_accent,
                    c_accent_txt, c_text_sec, ui_font, trust_hit,
                );
                let tog_hit = SettingsHit::BtToggleConnect(dev.mac.clone(), dev.connected);
                let tog_lbl = if dev.connected {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_pill_btn(
                    canvas, text, s, x + w - 148.0 * s, dy + 7.0 * s, 96.0 * s, 26.0 * s, &tog_lbl,
                    dev.connected, st.hovered == Some(&tog_hit), c_surface, c_border,
                    if dev.connected { c_ok } else { c_accent },
                    if dev.connected { Color::rgba(15, 18, 24, 255) } else { c_accent_txt },
                    c_text, ui_font, tog_hit,
                );
                let rm_hit = SettingsHit::BtRemove(dev.mac.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 44.0 * s, dy + 7.0 * s, 28.0 * s, 26.0 * s, "×",
                    false, st.hovered == Some(&rm_hit), c_surface, c_border, c_err, c_accent_txt,
                    c_err, mono_font, rm_hit,
                );
                dy += 48.0 * s;
            }
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Nearby / Discovered Devices
        let n_rows = nearby.len().clamp(1, 14);
        let c2_h = (44.0 + n_rows as f32 * 40.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);
        let n_hdr = vexel_i18n::tf(
            "settings.bluetooth.nearby_hdr",
            &[("count", &nearby.len().to_string())],
        );
        text.draw_text(
            canvas,
            &n_hdr,
            (x + 14.0 * s) as i32,
            (cy + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut ny = cy + 38.0 * s;
        if nearby.is_empty() {
            let msg = vexel_i18n::t("settings.bluetooth.no_nearby");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (ny + 6.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for dev in nearby.into_iter().take(14) {
                let lbl = format!("{}  ({})", dev.name, dev.mac);
                text.draw_text_ellipsized(
                    canvas,
                    &lbl,
                    (x + 16.0 * s) as i32,
                    (ny + 4.0 * s) as i32,
                    (w - 160.0 * s) as i32,
                    (26.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let pair_hit = SettingsHit::BtPair(dev.mac.clone());
                let pair_lbl = vexel_i18n::t("settings.bluetooth.pair");
                self.draw_pill_btn(
                    canvas, text, s, x + w - 134.0 * s, ny + 4.0 * s, 112.0 * s, 26.0 * s,
                    &pair_lbl, false, st.hovered == Some(&pair_hit), c_surface, c_border,
                    c_accent, c_accent_txt, c_text, ui_font, pair_hit,
                );
                ny += 40.0 * s;
            }
        }
        self.track_bottom(cy + c2_h);
    }
}
