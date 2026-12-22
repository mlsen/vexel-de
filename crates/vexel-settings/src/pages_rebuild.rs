//! What a failed system rebuild printed, shown under the Apply button of the System page.

use std::path::Path;

use vexel_protocol::ManagedApplyFailure;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

/// Lines shown before "Show all" is pressed. The excerpt starts at the error message, so
/// these are the ones that say what went wrong.
pub const COLLAPSED_LINES: usize = 8;

/// The lines to show and whether there is more to expand.
pub fn visible_lines(failure: &ManagedApplyFailure, expanded: bool) -> (&[String], bool) {
    let expandable = failure.excerpt.len() > COLLAPSED_LINES;
    if expanded || !expandable {
        (&failure.excerpt, expandable)
    } else {
        (&failure.excerpt[..COLLAPSED_LINES], true)
    }
}

/// `path` with the home directory written as `~`.
pub fn display_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

impl SettingsRenderer {
    /// Draws the panel at `y` and returns the y below it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_rebuild_failure(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        failure: &ManagedApplyFailure,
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
        let mut cy = y + 10.0 * s;

        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.system.rebuild_failed"),
            x as i32,
            cy as i32,
            w as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.6 * s,
                bold: true,
                color: c_err,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += 20.0 * s;
        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.system.rebuild_failed_desc"),
            x as i32,
            cy as i32,
            w as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.4 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += 24.0 * s;

        let (lines, expandable) = visible_lines(failure, st.managed_nix_failure_expanded);
        let body = lines.join("\n");
        let pad = 10.0 * s;
        let body_style = TextStyle {
            font_family: mono_font,
            monospace: true,
            size: 11.0 * s,
            color: c_text_sec,
            align: TextAlign::Left,
            ..Default::default()
        };
        let body_w = (w - pad * 2.0).max(40.0 * s) as i32;
        let body_h = text
            .measure_wrapped_height(&body, body_w, 1.35, body_style)
            .max((16.0 * s) as i32);
        let box_h = body_h as f32 + pad * 2.0;
        canvas.fill_rounded_rect(x, cy, w, box_h, 6.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, box_h, 6.0 * s, 1.0, c_border);
        text.draw_text_wrapped(
            canvas,
            &body,
            (x + pad) as i32,
            (cy + pad) as i32,
            body_w,
            body_h,
            1.35,
            body_style,
        );
        cy += box_h + 6.0 * s;

        if let Some(path) = failure.log_path.as_deref() {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let note = vexel_i18n::tf(
                "settings.system.rebuild_log_saved",
                &[
                    ("lines", &failure.log_lines.to_string()),
                    ("path", &display_path(path, home.as_deref())),
                ],
            );
            text.draw_text_ellipsized(
                canvas,
                &note,
                x as i32,
                cy as i32,
                w as i32,
                (18.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += 22.0 * s;
        }

        let bh = 28.0 * s;
        let mut bx = x;
        let mut buttons: Vec<(String, SettingsHit, f32)> = Vec::with_capacity(3);
        if expandable {
            let key = if st.managed_nix_failure_expanded {
                "settings.system.rebuild_show_less"
            } else {
                "settings.system.rebuild_show_all"
            };
            buttons.push((vexel_i18n::t(key), SettingsHit::ToggleRebuildLog, 150.0));
        }
        buttons.push((
            vexel_i18n::t("settings.system.rebuild_copy"),
            SettingsHit::CopyRebuildLog,
            170.0,
        ));
        buttons.push((
            vexel_i18n::t("common.close"),
            SettingsHit::DismissRebuildLog,
            110.0,
        ));
        for (label, hit, bw) in buttons {
            let bw = bw * s;
            self.draw_action_btn(
                canvas,
                text,
                s,
                bx,
                cy,
                bw,
                bh,
                &label,
                ActionBtnStyle::Secondary,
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
        cy + bh + 6.0 * s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(lines: usize) -> ManagedApplyFailure {
        ManagedApplyFailure {
            summary: "error: boom".into(),
            excerpt: (0..lines).map(|i| format!("line {i}")).collect(),
            log_lines: lines + 100,
            log_path: None,
        }
    }

    #[test]
    fn short_excerpts_are_shown_whole_and_long_ones_collapse() {
        let short = failure(COLLAPSED_LINES);
        assert_eq!(visible_lines(&short, false), (&short.excerpt[..], false));

        let long = failure(40);
        let (shown, expandable) = visible_lines(&long, false);
        assert_eq!(shown.len(), COLLAPSED_LINES);
        assert_eq!(shown[0], "line 0", "the error message comes first");
        assert!(expandable);
        assert_eq!(visible_lines(&long, true), (&long.excerpt[..], true));
    }

    #[test]
    fn log_path_is_shortened_to_the_home_directory() {
        let home = Path::new("/home/ml");
        assert_eq!(
            display_path(
                Path::new("/home/ml/.local/state/vexel/system-rebuild.log"),
                Some(home)
            ),
            "~/.local/state/vexel/system-rebuild.log"
        );
        assert_eq!(
            display_path(Path::new("/var/state/x.log"), Some(home)),
            "/var/state/x.log"
        );
        assert_eq!(display_path(Path::new("/a/b"), None), "/a/b");
    }
}
