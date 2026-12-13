use vexel_protocol::sys::audio::AudioSnapshot;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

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
        text.draw_text(
            canvas,
            &title,
            x as i32,
            y as i32,
            (w - 150.0 * s).max(120.0 * s) as i32,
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
        let ref_hit = SettingsHit::AudioRefresh;
        let ref_lbl = vexel_i18n::t("settings.displays.refresh");
        self.draw_pill_btn(
            canvas, text, s, x + w - 134.0 * s, y, 134.0 * s, 28.0 * s, &ref_lbl,
            false, st.hovered == Some(&ref_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, ref_hit,
        );

        let mut cy = y + 40.0 * s;

        // Card 1: Master Output Volume + Output Devices (Sinks)
        let sink_rows = snap.sinks.len().max(1);
        let c1_h = (118.0 + sink_rows as f32 * 38.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);

        let vol_pct = snap
            .default_sink()
            .map(|d| d.volume_pct)
            .unwrap_or(st.audio_net.volume_pct);
        let muted = snap.default_sink().map(|d| d.muted).unwrap_or(st.audio_net.muted);

        let vol_lbl = if muted {
            vexel_i18n::tf("settings.audionet.volume_muted", &[("pct", &vol_pct.to_string())])
        } else {
            vexel_i18n::tf("settings.audionet.volume", &[("pct", &vol_pct.to_string())])
        };
        text.draw_text(
            canvas,
            &vol_lbl,
            (x + 14.0 * s) as i32,
            (cy + 14.0 * s) as i32,
            (w - 160.0 * s) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let mute_hit = SettingsHit::ToggleMute;
        let mute_lbl = if muted {
            vexel_i18n::t("settings.audionet.unmute")
        } else {
            vexel_i18n::t("settings.audionet.mute")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 136.0 * s, cy + 12.0 * s, 122.0 * s, 28.0 * s, &mute_lbl,
            muted, st.hovered == Some(&mute_hit), c_surface, c_border, c_warn,
            Color::rgba(15, 18, 24, 255), c_text, ui_font, mute_hit,
        );

        // Master output slider
        let sl_x = x + 14.0 * s;
        let sl_y = cy + 52.0 * s;
        let sl_w = w - 28.0 * s;
        let sl_h = 24.0 * s;
        let track_h = 8.0 * s;
        let track_y = sl_y + (sl_h - track_h) * 0.5;
        let frac = (vol_pct as f32 / 100.0).clamp(0.0, 1.0);
        canvas.fill_rounded_rect(sl_x, track_y, sl_w, track_h, 4.0 * s, c_border.with_alpha(120));
        if frac > 0.005 {
            canvas.fill_rounded_rect(
                sl_x,
                track_y,
                (sl_w * frac).max(8.0 * s),
                track_h,
                4.0 * s,
                if muted { c_muted } else { c_accent },
            );
        }
        let knob_r = 9.0 * s;
        canvas.fill_rounded_rect(
            sl_x + sl_w * frac - knob_r,
            track_y + track_h * 0.5 - knob_r,
            knob_r * 2.0,
            knob_r * 2.0,
            knob_r,
            c_text,
        );
        self.volume_slider_rect = Some((sl_x, sl_y, sl_w, sl_h));
        self.push_hit(sl_x, sl_y, sl_w, sl_h, SettingsHit::VolumeSlider);

        let out_hdr = vexel_i18n::t("settings.audio.outputs_hdr");
        text.draw_text(
            canvas,
            &out_hdr,
            (x + 14.0 * s) as i32,
            (cy + 86.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.0 * s,
                bold: true,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut sy = cy + 110.0 * s;
        if snap.sinks.is_empty() {
            let msg = vexel_i18n::t("settings.audio.no_devices");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (sy + 4.0 * s) as i32,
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
            for sink in &snap.sinks {
                let rh = 32.0 * s;
                let hit = SettingsHit::AudioSelectSink(sink.name.clone());
                let hov = st.hovered == Some(&hit);
                canvas.fill_rounded_rect(
                    x + 12.0 * s,
                    sy,
                    w - 24.0 * s,
                    rh,
                    6.0 * s,
                    if sink.is_default {
                        c_accent.with_alpha(38)
                    } else if hov {
                        c_bg
                    } else {
                        c_bg.with_alpha(120)
                    },
                );
                canvas.stroke_rounded_rect(
                    x + 12.0 * s,
                    sy,
                    w - 24.0 * s,
                    rh,
                    6.0 * s,
                    1.0,
                    if sink.is_default { c_accent } else { c_border },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &sink.description,
                    (x + 22.0 * s) as i32,
                    sy as i32,
                    (w - 130.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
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
                    (x + w - 104.0 * s) as i32,
                    sy as i32,
                    (82.0 * s) as i32,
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
                self.push_hit(x + 12.0 * s, sy, w - 24.0 * s, rh, hit);
                sy += 38.0 * s;
            }
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Input / Microphone Devices
        let src_rows = snap.sources.len().max(1);
        let c2_h = (82.0 + src_rows as f32 * 38.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);

        let mic_pct = snap.default_source().map(|d| d.volume_pct).unwrap_or(100);
        let mic_muted = snap.default_source().map(|d| d.muted).unwrap_or(false);
        let mic_hdr = vexel_i18n::tf(
            "settings.audio.inputs_hdr",
            &[("pct", &mic_pct.to_string())],
        );
        text.draw_text(
            canvas,
            &mic_hdr,
            (x + 14.0 * s) as i32,
            (cy + 14.0 * s) as i32,
            (w - 280.0 * s).max(120.0 * s) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let m_minus = SettingsHit::AudioStepMic(-10);
        self.draw_pill_btn(
            canvas, text, s, x + w - 244.0 * s, cy + 12.0 * s, 44.0 * s, 26.0 * s, "-10%",
            false, st.hovered == Some(&m_minus), c_surface, c_border, c_accent, c_accent_txt,
            c_text, mono_font, m_minus,
        );
        let m_plus = SettingsHit::AudioStepMic(10);
        self.draw_pill_btn(
            canvas, text, s, x + w - 194.0 * s, cy + 12.0 * s, 44.0 * s, 26.0 * s, "+10%",
            false, st.hovered == Some(&m_plus), c_surface, c_border, c_accent, c_accent_txt,
            c_text, mono_font, m_plus,
        );
        let mm_hit = SettingsHit::AudioToggleMicMute;
        let mm_lbl = if mic_muted {
            vexel_i18n::t("settings.audionet.unmute")
        } else {
            vexel_i18n::t("settings.audionet.mute")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 142.0 * s, cy + 12.0 * s, 128.0 * s, 26.0 * s, &mm_lbl,
            mic_muted, st.hovered == Some(&mm_hit), c_surface, c_border, c_warn,
            Color::rgba(15, 18, 24, 255), c_text, ui_font, mm_hit,
        );

        // Visual mic level bar
        let mb_y = cy + 48.0 * s;
        let mb_w = w - 28.0 * s;
        canvas.fill_rounded_rect(x + 14.0 * s, mb_y, mb_w, 6.0 * s, 3.0 * s, c_border.with_alpha(120));
        let mfrac = (mic_pct as f32 / 100.0).clamp(0.0, 1.0);
        if mfrac > 0.01 {
            canvas.fill_rounded_rect(
                x + 14.0 * s,
                mb_y,
                (mb_w * mfrac).max(6.0 * s),
                6.0 * s,
                3.0 * s,
                if mic_muted { c_muted } else { c_accent },
            );
        }

        let mut iy = cy + 68.0 * s;
        if snap.sources.is_empty() {
            let msg = vexel_i18n::t("settings.audio.no_devices");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (iy + 4.0 * s) as i32,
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
            for src in &snap.sources {
                let rh = 32.0 * s;
                let hit = SettingsHit::AudioSelectSource(src.name.clone());
                let hov = st.hovered == Some(&hit);
                canvas.fill_rounded_rect(
                    x + 12.0 * s,
                    iy,
                    w - 24.0 * s,
                    rh,
                    6.0 * s,
                    if src.is_default {
                        c_accent.with_alpha(38)
                    } else if hov {
                        c_bg
                    } else {
                        c_bg.with_alpha(120)
                    },
                );
                canvas.stroke_rounded_rect(
                    x + 12.0 * s,
                    iy,
                    w - 24.0 * s,
                    rh,
                    6.0 * s,
                    1.0,
                    if src.is_default { c_accent } else { c_border },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &src.description,
                    (x + 22.0 * s) as i32,
                    iy as i32,
                    (w - 130.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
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
                    (x + w - 104.0 * s) as i32,
                    iy as i32,
                    (82.0 * s) as i32,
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
                self.push_hit(x + 12.0 * s, iy, w - 24.0 * s, rh, hit);
                iy += 38.0 * s;
            }
        }
        self.track_bottom(cy + c2_h);
        cy += c2_h + 14.0 * s;

        // Card 3: Per-Application Volume Mixer (Sink Inputs)
        let app_rows = snap.streams.len().max(1);
        let c3_h = (44.0 + app_rows as f32 * 48.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c3_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c3_h, 8.0 * s, 1.0, c_border);

        let app_hdr = vexel_i18n::tf(
            "settings.audio.apps_hdr",
            &[("count", &snap.streams.len().to_string())],
        );
        text.draw_text(
            canvas,
            &app_hdr,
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
        let mut ay = cy + 38.0 * s;
        if snap.streams.is_empty() {
            let msg = vexel_i18n::t("settings.audio.no_streams");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (ay + 8.0 * s) as i32,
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
            for stream in &snap.streams {
                let rh = 40.0 * s;
                canvas.fill_rounded_rect(x + 12.0 * s, ay, w - 24.0 * s, rh, 6.0 * s, c_bg.with_alpha(130));
                canvas.stroke_rounded_rect(x + 12.0 * s, ay, w - 24.0 * s, rh, 6.0 * s, 1.0, c_border);
                let title_str = if stream.media_name.is_empty() || stream.media_name == stream.app_name {
                    stream.app_name.clone()
                } else {
                    format!("{}  ·  {}", stream.app_name, stream.media_name)
                };
                text.draw_text_ellipsized(
                    canvas,
                    &title_str,
                    (x + 22.0 * s) as i32,
                    (ay + 4.0 * s) as i32,
                    (w - 270.0 * s).max(100.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                // Stream progress bar
                let bar_x = x + 22.0 * s;
                let bar_y = ay + 26.0 * s;
                let bar_w = (w - 280.0 * s).max(90.0 * s);
                canvas.fill_rounded_rect(bar_x, bar_y, bar_w, 6.0 * s, 3.0 * s, c_border.with_alpha(120));
                let sfrac = (stream.volume_pct as f32 / 100.0).clamp(0.0, 1.0);
                if sfrac > 0.01 {
                    canvas.fill_rounded_rect(
                        bar_x,
                        bar_y,
                        (bar_w * sfrac).max(6.0 * s),
                        6.0 * s,
                        3.0 * s,
                        if stream.muted { c_muted } else { c_accent },
                    );
                }
                let minus_hit = SettingsHit::AudioStepStream(stream.index, -10);
                self.draw_pill_btn(
                    canvas, text, s, x + w - 238.0 * s, ay + 7.0 * s, 36.0 * s, 26.0 * s, "-",
                    false, st.hovered == Some(&minus_hit), c_surface, c_border, c_accent,
                    c_accent_txt, c_text, mono_font, minus_hit,
                );
                text.draw_text(
                    canvas,
                    &format!("{}%", stream.volume_pct),
                    (x + w - 198.0 * s) as i32,
                    (ay + 7.0 * s) as i32,
                    (42.0 * s) as i32,
                    (26.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * s,
                        bold: true,
                        color: if stream.muted { c_muted } else { c_text },
                        align: TextAlign::Center,
                    },
                );
                let plus_hit = SettingsHit::AudioStepStream(stream.index, 10);
                self.draw_pill_btn(
                    canvas, text, s, x + w - 152.0 * s, ay + 7.0 * s, 36.0 * s, 26.0 * s, "+",
                    false, st.hovered == Some(&plus_hit), c_surface, c_border, c_accent,
                    c_accent_txt, c_text, mono_font, plus_hit,
                );
                let sm_hit = SettingsHit::AudioMuteStream(stream.index, !stream.muted);
                let sm_lbl = if stream.muted {
                    vexel_i18n::t("settings.audionet.unmute")
                } else {
                    vexel_i18n::t("settings.audionet.mute")
                };
                self.draw_pill_btn(
                    canvas, text, s, x + w - 108.0 * s, ay + 7.0 * s, 86.0 * s, 26.0 * s,
                    &sm_lbl,
                    stream.muted, st.hovered == Some(&sm_hit), c_surface, c_border, c_warn,
                    Color::rgba(15, 18, 24, 255), c_text, ui_font, sm_hit,
                );
                ay += 48.0 * s;
            }
        }
        self.track_bottom(cy + c3_h);
    }
}
