use vexel_protocol::sys::bluetooth::BluetoothSnapshot;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::bt_pair::{format_passkey, PairDialog, PairPrompt, PASSKEY_DIGITS};
use crate::design_b::ActionBtnStyle;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct BtPageState {
    pub snapshot: BluetoothSnapshot,
    pub loading: bool,
    pub loaded_once: bool,
    /// The device being paired and what BlueZ currently asks about it.
    pub pairing: Option<PairDialog>,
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

        if let Some(dialog) = bt.pairing.as_ref() {
            cy = self.draw_pair_card(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                dialog,
                st,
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
            );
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

/// What the pairing card says and offers for the state of `dialog`: the catalogue key of
/// its text, the code to show large (a passkey or PIN) and the key of the accept button.
pub(crate) fn pair_card_content(
    dialog: &PairDialog,
) -> (&'static str, Option<String>, Option<&'static str>) {
    if dialog.cancelling {
        return ("settings.bluetooth.pair_cancelling", None, None);
    }
    if dialog.answered {
        return ("settings.bluetooth.pair_sending", None, None);
    }
    match &dialog.prompt {
        None => ("settings.bluetooth.pair_waiting", None, None),
        Some(PairPrompt::ConfirmPasskey(passkey)) => (
            "settings.bluetooth.pair_confirm",
            Some(format_passkey(*passkey)),
            Some("settings.bluetooth.pair_confirm_yes"),
        ),
        Some(PairPrompt::TypePasskey { passkey, .. }) => (
            "settings.bluetooth.pair_type_passkey",
            Some(format_passkey(*passkey)),
            None,
        ),
        Some(PairPrompt::TypePin(pin)) => {
            ("settings.bluetooth.pair_type_pin", Some(pin.clone()), None)
        }
        Some(PairPrompt::EnterPin) => (
            "settings.bluetooth.pair_enter_pin",
            None,
            Some("settings.bluetooth.pair"),
        ),
        Some(PairPrompt::EnterPasskey) => (
            "settings.bluetooth.pair_enter_passkey",
            None,
            Some("settings.bluetooth.pair"),
        ),
        Some(PairPrompt::Authorize) => (
            "settings.bluetooth.pair_authorize",
            None,
            Some("settings.bluetooth.pair"),
        ),
    }
}

impl SettingsRenderer {
    /// The card for the pairing in progress, above the device lists. Returns the y below it.
    #[allow(clippy::too_many_arguments)]
    fn draw_pair_card(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        dialog: &PairDialog,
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
    ) -> f32 {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let (body_key, code, accept_key) = pair_card_content(dialog);
        let wants_input = dialog.awaits_input();

        let pad = 12.0 * s;
        let inner_w = (w - pad * 2.0).max(80.0 * s);
        let body = vexel_i18n::t(body_key);
        let body_style = TextStyle {
            font_family: ui_font,
            size: 12.0 * s,
            color: c_text_sec,
            align: TextAlign::Left,
            ..Default::default()
        };
        let body_h = text
            .measure_wrapped_height(&body, inner_w as i32, 1.35, body_style)
            .max((17.0 * s) as i32) as f32;
        let code_h = if code.is_some() { 40.0 * s } else { 0.0 };
        let input_h = if wants_input { 38.0 * s } else { 0.0 };
        let error_h = if dialog.input_error { 18.0 * s } else { 0.0 };
        let btn_h = 28.0 * s;
        let card_h = pad + 22.0 * s + body_h + code_h + input_h + error_h + 8.0 * s + btn_h + pad;

        canvas.fill_rounded_rect(x, y, w, card_h, 6.0 * s, c_surface.with_alpha(110));
        canvas.stroke_rounded_rect(x, y, w, card_h, 6.0 * s, 1.3 * s, c_accent);

        let mut cy = y + pad;
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::tf("settings.bluetooth.pair_title", &[("name", &dialog.name)]),
            (x + pad) as i32,
            cy as i32,
            inner_w as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.6 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += 22.0 * s;
        text.draw_text_wrapped(
            canvas,
            &body,
            (x + pad) as i32,
            cy as i32,
            inner_w as i32,
            body_h as i32,
            1.35,
            body_style,
        );
        cy += body_h;

        if let Some(code) = code {
            // Digits the device has received so far, for a passkey typed on a keyboard.
            let progress = match dialog.prompt {
                Some(PairPrompt::TypePasskey { entered, .. }) => {
                    let done = (entered as usize).min(PASSKEY_DIGITS);
                    format!(
                        "    {}{}",
                        "●".repeat(done),
                        "○".repeat(PASSKEY_DIGITS - done)
                    )
                }
                _ => String::new(),
            };
            text.draw_text(
                canvas,
                &format!("{code}{progress}"),
                (x + pad) as i32,
                (cy + 4.0 * s) as i32,
                inner_w as i32,
                (32.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 22.0 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                },
            );
            cy += code_h;
        }

        if wants_input {
            self.draw_inline_field(
                canvas,
                text,
                s,
                x + pad,
                cy + 6.0 * s,
                (220.0 * s).min(inner_w),
                28.0 * s,
                &format!("{}|", dialog.input),
                false,
                true,
                c_bg,
                if dialog.input_error { c_err } else { c_border },
                if dialog.input_error { c_err } else { c_accent },
                c_text,
                c_muted,
                mono_font,
                SettingsHit::BtPairInput,
            );
            cy += input_h;
        }
        if dialog.input_error {
            let key = match dialog.prompt {
                Some(PairPrompt::EnterPasskey) => "settings.bluetooth.pair_bad_passkey",
                _ => "settings.bluetooth.pair_bad_pin",
            };
            text.draw_text(
                canvas,
                &vexel_i18n::t(key),
                (x + pad) as i32,
                cy as i32,
                inner_w as i32,
                (16.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    color: c_err,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += error_h;
        }

        cy += 8.0 * s;
        let mut bx = x + pad;
        let mut buttons: Vec<(String, SettingsHit, ActionBtnStyle, f32)> = Vec::with_capacity(2);
        if let Some(key) = accept_key.filter(|_| dialog.awaits_answer()) {
            buttons.push((
                vexel_i18n::t(key),
                SettingsHit::BtPairAccept,
                ActionBtnStyle::Primary,
                130.0,
            ));
        }
        if !dialog.cancelling {
            buttons.push((
                vexel_i18n::t("common.cancel"),
                SettingsHit::BtPairCancel,
                ActionBtnStyle::Secondary,
                110.0,
            ));
        }
        for (label, hit, style, bw) in buttons {
            let bw = bw * s;
            self.draw_action_btn(
                canvas,
                text,
                s,
                bx,
                cy,
                bw,
                btn_h,
                &label,
                style,
                st.hovered == Some(&hit),
                hit,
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
            bx += bw + 10.0 * s;
        }
        self.track_bottom(y + card_h);
        y + card_h + 14.0 * s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_card_offers_what_the_prompt_needs() {
        let mut d = PairDialog::new("AA:BB:CC:DD:EE:FF", "Pixel 9");
        assert_eq!(
            pair_card_content(&d),
            ("settings.bluetooth.pair_waiting", None, None)
        );

        d.on_prompt(PairPrompt::ConfirmPasskey(42));
        assert_eq!(
            pair_card_content(&d),
            (
                "settings.bluetooth.pair_confirm",
                Some("000 042".to_string()),
                Some("settings.bluetooth.pair_confirm_yes")
            )
        );
        d.accept();
        assert_eq!(
            pair_card_content(&d),
            ("settings.bluetooth.pair_sending", None, None),
            "answered: nothing left to press but Cancel"
        );

        d.on_prompt(PairPrompt::TypePasskey {
            passkey: 987654,
            entered: 2,
        });
        let (key, code, accept) = pair_card_content(&d);
        assert_eq!(key, "settings.bluetooth.pair_type_passkey");
        assert_eq!(code.as_deref(), Some("987 654"));
        assert_eq!(accept, None, "the device ends this, not a button");

        d.on_prompt(PairPrompt::TypePin("4711".into()));
        assert_eq!(pair_card_content(&d).1.as_deref(), Some("4711"));

        for prompt in [
            PairPrompt::EnterPin,
            PairPrompt::EnterPasskey,
            PairPrompt::Authorize,
        ] {
            d.on_prompt(prompt.clone());
            let (_, code, accept) = pair_card_content(&d);
            assert_eq!(code, None, "{prompt:?}");
            assert_eq!(accept, Some("settings.bluetooth.pair"), "{prompt:?}");
        }

        d.cancelling = true;
        assert_eq!(
            pair_card_content(&d),
            ("settings.bluetooth.pair_cancelling", None, None)
        );
    }
}
