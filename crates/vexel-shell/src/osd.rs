use std::fs;
use std::path::Path;
use std::process::Command;

use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsdKind {
    Volume {
        pct: u8,
        muted: bool,
    },
    Brightness {
        pct: u8,
    },
    Desktop {
        current: u8,
        total: u8,
    },
    Layout {
        code: [u8; 4],
        len: u8,
    },
    /// `None`: there is no microphone.
    Mic {
        muted: Option<bool>,
    },
    /// Catalogue key of the text.
    Media(&'static str),
    Copied,
    CopyFailed,
}

impl OsdKind {
    pub fn layout(short: &str) -> Self {
        let mut code = [0u8; 4];
        let bytes = short.as_bytes();
        let len = bytes.len().min(4);
        code[..len].copy_from_slice(&bytes[..len]);
        Self::Layout {
            code,
            len: len as u8,
        }
    }
}

pub const OSD_WIDTH: u32 = 294;
pub const OSD_HEIGHT: u32 = 67;

/// Adjusts screen brightness by `delta_pct` (-100..=100) using `brightnessctl` or sysfs backlight.
/// Returns the resulting brightness percentage (0..=100) if a backlight device exists.
#[allow(dead_code)]
pub fn adjust_backlight(delta_pct: i32) -> Option<u8> {
    let arg = if delta_pct >= 0 {
        format!("+{}%", delta_pct.min(100))
    } else {
        format!("{}%-", (-delta_pct).min(100))
    };

    if let Ok(out) = Command::new("brightnessctl")
        .args(["-m", "set", &arg])
        .output()
    {
        if out.status.success() {
            if let Some(pct) = parse_brightnessctl_machine(&String::from_utf8_lossy(&out.stdout)) {
                return Some(pct);
            }
        }
    }

    // Fallback: direct /sys/class/backlight/* read/write
    let bl_root = Path::new("/sys/class/backlight");
    let entry = fs::read_dir(bl_root).ok()?.flatten().next()?;
    let dir = entry.path();
    let max_val: i64 = fs::read_to_string(dir.join("max_brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if max_val <= 0 {
        return None;
    }
    let cur_val: i64 = fs::read_to_string(dir.join("brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let cur_pct = ((cur_val * 100 + max_val / 2) / max_val) as i32;
    let next_pct = (cur_pct + delta_pct).clamp(5, 100);
    let next_val = ((next_pct as i64) * max_val / 100).clamp(1, max_val);
    let _ = fs::write(dir.join("brightness"), next_val.to_string());
    Some(next_pct as u8)
}

pub fn parse_brightnessctl_machine(stdout: &str) -> Option<u8> {
    // Format: device,class,current,pct%,max (e.g. amdgpu_bl0,backlight,128,50%,255)
    for line in stdout.lines() {
        let mut parts = line.split(',');
        let _dev = parts.next();
        let _cls = parts.next();
        let _cur = parts.next();
        if let Some(pct_str) = parts.next() {
            if let Ok(v) = pct_str.trim().trim_end_matches('%').parse::<u8>() {
                return Some(v.min(100));
            }
        }
    }
    None
}

pub fn render_osd(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    theme: &Theme,
    kind: OsdKind,
    buf_scale: f32,
) {
    let w = canvas.width() as f32;
    let h = canvas.height() as f32;
    let s = vexel_ui::ui_layout_scale(buf_scale);

    let is_fluent = theme.effects.blur_radius > 0;
    let is_light = theme.meta.appearance == Appearance::Light;
    let bg_raw = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
    let bg = if is_fluent {
        bg_raw.with_alpha(232)
    } else {
        bg_raw.with_alpha(248)
    };
    let border = if is_fluent {
        Color::rgba(158, 184, 236, 84)
    } else {
        Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255))
    };
    let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
    let warn = Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255));
    let err = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
    let fg = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
    let fg_sec = Color::from_hex_or(
        &theme.colors.text_secondary,
        Color::rgba(154, 163, 181, 255),
    );
    let track_bg = if is_light {
        Color::rgba(15, 23, 42, 26)
    } else {
        Color::rgba(255, 255, 255, 26)
    };

    let radius = (theme.geometry.popover_radius as f32 * s).max(10.0 * s * 0.5);
    canvas.clear(Color::TRANSPARENT);
    canvas.fill_rounded_rect(0.0, 0.0, w, h, radius, bg);
    canvas.stroke_rounded_rect(0.0, 0.0, w, h, radius, (1.25 * s).max(1.5), border);

    let (badge, label, right_lbl, pct_opt, bar_col) = match kind {
        OsdKind::Volume { pct, muted } => {
            if muted {
                // Keep retained volume level visible (dimmed) instead of displaying 0%
                (
                    "MUTE",
                    vexel_i18n::t("shell.osd.muted"),
                    format!("{}%", pct.min(100)),
                    Some(pct.min(100)),
                    err,
                )
            } else {
                (
                    "VOL",
                    vexel_i18n::t("shell.osd.volume"),
                    format!("{}%", pct.min(100)),
                    Some(pct.min(100)),
                    accent,
                )
            }
        }
        OsdKind::Brightness { pct } => (
            "BRI",
            vexel_i18n::t("shell.osd.brightness"),
            format!("{}%", pct.min(100)),
            Some(pct.min(100)),
            warn,
        ),
        OsdKind::Desktop { current, total } => {
            let pct = if total > 0 {
                ((current as u32 * 100) / total as u32).min(100) as u8
            } else {
                100
            };
            (
                "WS",
                vexel_i18n::tf("shell.osd.desktop", &[("desktop", &current.to_string())]),
                format!("{current} / {total}"),
                Some(pct),
                accent,
            )
        }
        OsdKind::Layout { code, len } => {
            let s_code = std::str::from_utf8(&code[..len as usize]).unwrap_or("US");
            (
                "KB",
                vexel_i18n::t("shell.osd.keyboard_layout"),
                s_code.to_string(),
                None,
                accent,
            )
        }
        OsdKind::Mic { muted } => {
            let (key, col) = match muted {
                Some(true) => ("shell.osd.mic_off", err),
                Some(false) => ("shell.osd.mic_on", accent),
                None => ("shell.osd.mic_missing", warn),
            };
            ("MIC", vexel_i18n::t(key), String::new(), None, col)
        }
        OsdKind::Media(key) => ("MED", vexel_i18n::t(key), String::new(), None, accent),
        OsdKind::CopyFailed => (
            "!",
            vexel_i18n::t("shell.osd.copy_failed"),
            String::new(),
            None,
            err,
        ),
        OsdKind::Copied => (
            "OK",
            vexel_i18n::t("ux.copied_toast"),
            String::new(),
            None,
            Color::from_hex_or(&theme.colors.ok, accent),
        ),
    };

    let pad = 12.0 * s;
    let badge_w = 42.0 * s;
    let badge_h = 28.0 * s;
    let badge_y = (h - badge_h) * 0.5;
    canvas.fill_rounded_rect(
        pad,
        badge_y,
        badge_w,
        badge_h,
        6.0 * s,
        bar_col.with_alpha(44),
    );

    let mono_font = theme.typography.mono_font.clone();
    let ui_font = theme.typography.ui_font.clone();
    text.draw_text(
        canvas,
        badge,
        pad as i32,
        badge_y as i32,
        badge_w as i32,
        badge_h as i32,
        TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: 10.5 * s,
            bold: true,
            color: bar_col,
            align: TextAlign::Center,
        },
    );

    let content_x = pad + badge_w + 10.0 * s;
    let content_w = (w - content_x - pad).max(40.0);
    let top_y = if pct_opt.is_some() {
        9.0 * s
    } else {
        (h - 18.0 * s) * 0.5
    };

    text.draw_text_ellipsized(
        canvas,
        &label,
        content_x as i32,
        top_y as i32,
        (if right_lbl.is_empty() {
            content_w
        } else {
            content_w * 0.68
        }) as i32,
        (18.0 * s) as i32,
        TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: 11.5 * s,
            bold: true,
            color: fg,
            align: TextAlign::Left,
        },
    );

    if !right_lbl.is_empty() {
        text.draw_text(
            canvas,
            &right_lbl,
            (content_x + content_w * 0.65) as i32,
            top_y as i32,
            (content_w * 0.35) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 11.0 * s,
                bold: true,
                color: fg_sec,
                align: TextAlign::Right,
            },
        );
    }

    if let Some(pct) = pct_opt {
        let track_h = 7.0 * s;
        let track_y = h - pad - track_h - 3.0 * s;
        canvas.fill_rounded_rect(
            content_x,
            track_y,
            content_w,
            track_h,
            track_h * 0.5,
            track_bg,
        );
        let fill_w = (content_w * (pct as f32 / 100.0)).clamp(0.0, content_w);
        if fill_w > 1.5 {
            let fill_col = if matches!(kind, OsdKind::Volume { muted: true, .. }) {
                bar_col.with_alpha(120)
            } else {
                bar_col
            };
            canvas.fill_rounded_rect(content_x, track_y, fill_w, track_h, track_h * 0.5, fill_col);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_brightnessctl_and_renders_osd() {
        assert_eq!(
            parse_brightnessctl_machine("amdgpu_bl0,backlight,128,50%,255\n"),
            Some(50)
        );
        assert_eq!(parse_brightnessctl_machine("invalid"), None);

        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let mut canvas = Canvas::new(OSD_WIDTH * 2, OSD_HEIGHT * 2).unwrap();
        let mut text = TextEngine::new();
        render_osd(
            &mut canvas,
            &mut text,
            &theme,
            OsdKind::Volume {
                pct: 75,
                muted: false,
            },
            2.0,
        );
        // Interior center must be painted opaque/semi-opaque
        let mid = ((OSD_HEIGHT * OSD_WIDTH * 2 + OSD_WIDTH) * 4) as usize;
        assert!(canvas.as_rgba_bytes()[mid + 3] > 200);
    }

    #[test]
    fn microphone_and_media_keys_have_texts() {
        for key in [
            "mic_off",
            "mic_on",
            "mic_missing",
            "media_play_pause",
            "media_next",
            "media_previous",
            "keyboard_layout",
        ] {
            let key = format!("shell.osd.{key}");
            assert_ne!(vexel_i18n::t(&key), key);
        }

        // On and off can be told apart at a glance.
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let mut text = TextEngine::new();
        let mut render = |muted| {
            let mut canvas = Canvas::new(OSD_WIDTH, OSD_HEIGHT).unwrap();
            render_osd(&mut canvas, &mut text, &theme, OsdKind::Mic { muted }, 1.0);
            canvas.as_rgba_bytes().to_vec()
        };
        assert_ne!(render(Some(true)), render(Some(false)));
    }
}
