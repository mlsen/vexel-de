use vexel_protocol::sys::audio::AudioSnapshot;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct AudioPageState {
    pub snapshot: AudioSnapshot,
    pub loading: bool,
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_audio(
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
        let snap = &st.audio.snapshot;

        let title = vexel_i18n::t("settings.audio.title");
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
        let ref_hit = SettingsHit::AudioRefresh;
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

        // Section 1: Output Volume & Sinks
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.audio.outputs_hdr"),
            ui_font,
            c_accent,
            c_border,
        );

        let vol_pct = snap
            .default_sink()
            .map(|d| d.volume_pct)
            .unwrap_or(st.audio_net.volume_pct);
        let muted = snap
            .default_sink()
            .map(|d| d.muted)
            .unwrap_or(st.audio_net.muted);

        // Master Volume Row (Design B rectangular slider + flat mute button)
        let row_h = 54.0 * s;
        let mute_w = 104.0 * s;
        let mute_hit = SettingsHit::ToggleMute;
        let mute_lbl = if muted {
            vexel_i18n::t("settings.audionet.unmute")
        } else {
            vexel_i18n::t("settings.audionet.mute")
        };
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - mute_w,
            cy + (row_h - 28.0 * s) * 0.5,
            mute_w,
            28.0 * s,
            &mute_lbl,
            if muted {
                ActionBtnStyle::Danger
            } else {
                ActionBtnStyle::Secondary
            },
            st.hovered == Some(&mute_hit),
            mute_hit,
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

        let slider_right = x + w - mute_w - 14.0 * s;
        let track_w = (w * 0.36).clamp(160.0 * s, 260.0 * s);
        let frac = (vol_pct as f32 / 100.0).clamp(0.0, 1.0);
        let (sl_left, tr) = self.draw_slider(
            canvas,
            text,
            s,
            slider_right,
            cy,
            row_h,
            track_w,
            frac,
            &format!("{vol_pct}%"),
            &[],
            SettingsHit::VolumeSlider,
            st.hovered == Some(&SettingsHit::VolumeSlider),
            c_bg,
            c_border,
            if muted { c_muted } else { c_accent },
            c_muted,
            mono_font,
        );
        self.volume_slider_rect = Some((tr.x, tr.y - 8.0 * s, tr.w, tr.h + 16.0 * s));

        let vol_lbl = if muted {
            vexel_i18n::tf(
                "settings.audionet.volume_muted",
                &[("pct", &vol_pct.to_string())],
            )
        } else {
            vexel_i18n::tf("settings.audionet.volume", &[("pct", &vol_pct.to_string())])
        };
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (sl_left - x - 14.0 * s).max(90.0 * s),
            row_h,
            vol_lbl.split(':').next().unwrap_or(&vol_lbl).trim(),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Output devices list (clean radio rows)
        if snap.sinks.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.audio.no_devices"),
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
            for sink in &snap.sinks {
                let rh = 40.0 * s;
                let hit = SettingsHit::AudioSelectSink(sink.name.clone());
                let hov = st.hovered == Some(&hit);
                if sink.is_default {
                    canvas.fill_rounded_rect(
                        x,
                        cy + 2.0 * s,
                        w,
                        rh - 4.0 * s,
                        5.0 * s,
                        c_accent.with_alpha(20),
                    );
                } else if hov {
                    canvas.fill_rounded_rect(
                        x,
                        cy + 2.0 * s,
                        w,
                        rh - 4.0 * s,
                        5.0 * s,
                        c_surface.with_alpha(120),
                    );
                }

                // Crisp radio circle
                let rad = 13.0 * s;
                let rx = x + 6.0 * s;
                let ry = cy + (rh - rad) * 0.5;
                canvas.stroke_rounded_rect(
                    rx,
                    ry,
                    rad,
                    rad,
                    rad * 0.5,
                    1.3 * s,
                    if sink.is_default { c_accent } else { c_border },
                );
                if sink.is_default {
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

                text.draw_text_ellipsized(
                    canvas,
                    &sink.description,
                    (rx + rad + 10.0 * s) as i32,
                    cy as i32,
                    (w - 120.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.2 * s,
                        bold: sink.is_default,
                        color: if sink.is_default { c_text } else { c_text_sec },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let tag = if sink.is_default {
                    vexel_i18n::t("settings.audio.active")
                } else {
                    format!("{}%", sink.volume_pct)
                };
                text.draw_text(
                    canvas,
                    &tag,
                    (x + w - 92.0 * s) as i32,
                    cy as i32,
                    (86.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        bold: sink.is_default,
                        color: if sink.is_default { c_ok } else { c_muted },
                        align: TextAlign::Right,
                    },
                );
                self.push_hit(x, cy, w, rh, hit);
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 2: Input / Microphone
        cy += 20.0 * s;
        let mic_pct = snap.default_source().map(|d| d.volume_pct).unwrap_or(100);
        let mic_muted = snap.default_source().map(|d| d.muted).unwrap_or(false);
        let mic_hdr = vexel_i18n::tf(
            "settings.audio.inputs_hdr",
            &[("pct", &mic_pct.to_string())],
        );
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            mic_hdr.split('(').next().unwrap_or(&mic_hdr).trim(),
            ui_font,
            c_accent,
            c_border,
        );

        let row_h = 50.0 * s;
        let mm_hit = SettingsHit::AudioToggleMicMute;
        let mm_lbl = if mic_muted {
            vexel_i18n::t("settings.audionet.unmute")
        } else {
            vexel_i18n::t("settings.audionet.mute")
        };
        let mm_w = 104.0 * s;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - mm_w,
            cy + (row_h - 28.0 * s) * 0.5,
            mm_w,
            28.0 * s,
            &mm_lbl,
            if mic_muted {
                ActionBtnStyle::Danger
            } else {
                ActionBtnStyle::Secondary
            },
            st.hovered == Some(&mm_hit),
            mm_hit,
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
        let st_left = self.draw_stepper(
            canvas,
            text,
            s,
            x + w - mm_w - 10.0 * s,
            cy,
            row_h,
            &format!("{mic_pct}%"),
            mic_pct > 0,
            mic_pct < 150,
            SettingsHit::AudioStepMic(-10),
            SettingsHit::AudioStepMic(10),
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            if mic_muted { c_muted } else { c_text },
            c_muted,
            mono_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (st_left - x - 14.0 * s).max(90.0 * s),
            row_h,
            &mic_hdr,
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        if snap.sources.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.audio.no_devices"),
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
            for src in &snap.sources {
                let rh = 40.0 * s;
                let hit = SettingsHit::AudioSelectSource(src.name.clone());
                let hov = st.hovered == Some(&hit);
                if src.is_default {
                    canvas.fill_rounded_rect(
                        x,
                        cy + 2.0 * s,
                        w,
                        rh - 4.0 * s,
                        5.0 * s,
                        c_accent.with_alpha(20),
                    );
                } else if hov {
                    canvas.fill_rounded_rect(
                        x,
                        cy + 2.0 * s,
                        w,
                        rh - 4.0 * s,
                        5.0 * s,
                        c_surface.with_alpha(120),
                    );
                }
                let rad = 13.0 * s;
                let rx = x + 6.0 * s;
                let ry = cy + (rh - rad) * 0.5;
                canvas.stroke_rounded_rect(
                    rx,
                    ry,
                    rad,
                    rad,
                    rad * 0.5,
                    1.3 * s,
                    if src.is_default { c_accent } else { c_border },
                );
                if src.is_default {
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
                text.draw_text_ellipsized(
                    canvas,
                    &src.description,
                    (rx + rad + 10.0 * s) as i32,
                    cy as i32,
                    (w - 120.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.2 * s,
                        bold: src.is_default,
                        color: if src.is_default { c_text } else { c_text_sec },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let tag = if src.is_default {
                    vexel_i18n::t("settings.audio.active")
                } else {
                    format!("{}%", src.volume_pct)
                };
                text.draw_text(
                    canvas,
                    &tag,
                    (x + w - 92.0 * s) as i32,
                    cy as i32,
                    (86.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        bold: src.is_default,
                        color: if src.is_default { c_ok } else { c_muted },
                        align: TextAlign::Right,
                    },
                );
                self.push_hit(x, cy, w, rh, hit);
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 3: Per-Application Mixer
        cy += 20.0 * s;
        let app_hdr = vexel_i18n::tf(
            "settings.audio.apps_hdr",
            &[("count", &snap.streams.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &app_hdr, ui_font, c_accent, c_border,
        );
        if snap.streams.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.audio.no_streams"),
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
            for stream in &snap.streams {
                let rh = 50.0 * s;
                let sm_w = 88.0 * s;
                let sm_hit = SettingsHit::AudioMuteStream(stream.index, !stream.muted);
                let sm_lbl = if stream.muted {
                    vexel_i18n::t("settings.audionet.unmute")
                } else {
                    vexel_i18n::t("settings.audionet.mute")
                };
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - sm_w,
                    cy + (rh - 26.0 * s) * 0.5,
                    sm_w,
                    26.0 * s,
                    &sm_lbl,
                    if stream.muted {
                        ActionBtnStyle::Danger
                    } else {
                        ActionBtnStyle::Secondary
                    },
                    st.hovered == Some(&sm_hit),
                    sm_hit,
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
                let st_left = self.draw_stepper(
                    canvas,
                    text,
                    s,
                    x + w - sm_w - 8.0 * s,
                    cy,
                    rh,
                    &format!("{}%", stream.volume_pct),
                    stream.volume_pct > 0,
                    stream.volume_pct < 150,
                    SettingsHit::AudioStepStream(stream.index, -10),
                    SettingsHit::AudioStepStream(stream.index, 10),
                    st.hovered,
                    c_bg,
                    c_surface,
                    c_border,
                    if stream.muted { c_muted } else { c_text },
                    c_muted,
                    mono_font,
                );
                let sub = if stream.media_name.is_empty() || stream.media_name == stream.app_name {
                    None
                } else {
                    Some(stream.media_name.as_str())
                };
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (st_left - x - 14.0 * s).max(80.0 * s),
                    rh,
                    &stream.app_name,
                    sub,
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
