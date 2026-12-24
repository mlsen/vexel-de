use std::path::Path;

use vexel_protocol::{
    Appearance, ColorSchemePreference, KeyboardLayoutVisibility, NightLightMethod, OutputTransform,
    VrrMode,
};
use vexel_ui::{
    render_theme_wallpaper, Canvas, Color, ScrollbarMetrics, TextAlign, TextEngine, TextInput,
    TextStyle,
};

use crate::design_b::{ActionBtnStyle, DropdownId, DropdownItem};
use crate::fields::TextField;
use crate::keyboard::{self, KbLayout};
use crate::ui::{
    describe_action, describe_window_rule, NewActionKind, SettingsHit, SettingsRenderer, UiState,
    KB_ROW_H,
};

fn clean_label(raw: &str) -> &str {
    raw.split(':').next().unwrap_or(raw).trim()
}

impl SettingsRenderer {
    // =========================================================================
    // 1. APPEARANCE (Darstellung)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_appearance(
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

        let mut cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            &vexel_i18n::t("settings.appearance.title"),
            &vexel_i18n::t("settings.appearance.subtitle"),
            ui_font,
            c_text,
            c_muted,
        );

        // Theme Visual Preview Cards (Design B flat cards with radio indicator)
        let gap = 10.0 * s;
        let cols: usize = if st.themes.len() > 3 {
            4
        } else {
            st.themes.len().max(1)
        };
        let card_w = ((w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(116.0);
        let card_h = 114.0 * s;
        let rows = st.themes.len().div_ceil(cols).max(1);

        for (i, choice) in st.themes.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let cx = x + col as f32 * (card_w + gap);
            let card_y = cy + row as f32 * (card_h + gap);
            let active = st.theme.meta.id == choice.id;
            let hit = SettingsHit::SelectTheme(i);
            let hovered = st.hovered == Some(&hit);

            let card_fill = if active {
                c_accent.with_alpha(22)
            } else if hovered {
                c_surface.with_alpha(120)
            } else {
                Color::rgba(0, 0, 0, 0)
            };
            if card_fill.a > 0 {
                canvas.fill_rounded_rect(cx, card_y, card_w, card_h, 6.0 * s, card_fill);
            }
            canvas.stroke_rounded_rect(
                cx,
                card_y,
                card_w,
                card_h,
                6.0 * s,
                if active { 1.6 * s } else { 1.0 * s },
                if active {
                    c_accent
                } else if hovered {
                    c_muted
                } else {
                    c_border
                },
            );

            // Mini desktop preview inside top of card
            let px = cx + 7.0 * s;
            let py = card_y + 7.0 * s;
            let pw = card_w - 14.0 * s;
            let ph = 58.0 * s;
            let t_bg = Color::from_hex_or(&choice.theme.colors.bg, Color::rgba(20, 22, 28, 255));
            let t_surf =
                Color::from_hex_or(&choice.theme.colors.surface, Color::rgba(30, 34, 44, 255));
            let t_tb =
                Color::from_hex_or(&choice.theme.colors.titlebar, Color::rgba(24, 28, 36, 255));
            let t_bar =
                Color::from_hex_or(&choice.theme.colors.taskbar, Color::rgba(16, 18, 24, 255));
            let t_acc =
                Color::from_hex_or(&choice.theme.colors.accent, Color::rgba(76, 139, 245, 255));
            let t_txt = Color::from_hex_or(&choice.theme.colors.text_primary, Color::WHITE);

            if !self.wallpaper_thumbs.contains_key(choice.id) {
                if let Some(wp) = render_theme_wallpaper(120, 68, choice.id, t_bg, t_acc, 0.5) {
                    self.wallpaper_thumbs.insert(choice.id.to_string(), wp);
                }
            }
            if let Some(wp) = self.wallpaper_thumbs.get(choice.id) {
                canvas.draw_rgba_scaled(
                    wp.as_rgba_bytes(),
                    wp.width(),
                    wp.height(),
                    px as i32,
                    py as i32,
                    pw as i32,
                    ph as i32,
                );
            } else {
                canvas.fill_rounded_rect(px, py, pw, ph, 4.5 * s, t_bg);
            }
            // Mini window & taskbar
            let wx = px + 10.0 * s;
            let wy = py + 7.0 * s;
            let ww = pw - 20.0 * s;
            let wh = ph - 20.0 * s;
            canvas.fill_rounded_rect(wx, wy, ww, wh, 3.5 * s, t_surf);
            canvas.fill_rounded_rect(wx, wy, ww, 9.0 * s, 2.5 * s, t_tb);
            canvas.fill_rounded_rect(
                wx + 5.0 * s,
                wy + 13.0 * s,
                ww * 0.45,
                3.5 * s,
                1.5 * s,
                t_acc,
            );
            canvas.fill_rounded_rect(
                wx + 5.0 * s,
                wy + 20.0 * s,
                ww * 0.70,
                3.0 * s,
                1.5 * s,
                t_txt.with_alpha(120),
            );
            canvas.fill_rect_fast(
                px as i32,
                (py + ph - 9.0 * s) as i32,
                pw as i32,
                (9.0 * s) as i32,
                t_bar,
            );
            canvas.fill_rounded_rect(
                px + 4.0 * s,
                py + ph - 6.8 * s,
                13.0 * s,
                4.5 * s,
                1.5 * s,
                t_acc,
            );

            // Radio circle + Theme title & subtitle
            let rad = 12.0 * s;
            let rx = cx + 8.0 * s;
            let ry = card_y + 76.0 * s;
            canvas.stroke_rounded_rect(
                rx,
                ry,
                rad,
                rad,
                rad * 0.5,
                1.3 * s,
                if active { c_accent } else { c_border },
            );
            if active {
                let dot = 5.5 * s;
                canvas.fill_rounded_rect(
                    rx + (rad - dot) * 0.5,
                    ry + (rad - dot) * 0.5,
                    dot,
                    dot,
                    dot * 0.5,
                    c_accent,
                );
            }

            let tx = rx + rad + 7.0 * s;
            let tw = (card_w - (tx - cx) - 7.0 * s).max(40.0 * s);
            // Strip redundant "Catppuccin " prefix on compact 4-across cards so titles
            // ("Frappé", "Macchiato", "Mocha", "Latte") never truncate at default width.
            let card_title = choice
                .name
                .strip_prefix("Catppuccin ")
                .unwrap_or(choice.name);
            text.draw_text_ellipsized(
                canvas,
                card_title,
                tx.round() as i32,
                (card_y + 72.0 * s).round() as i32,
                tw.round() as i32,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.6 * s,
                    bold: true,
                    color: if active { c_accent } else { c_text },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let sub_txt = vexel_i18n::t(choice.subtitle_key);
            text.draw_text_ellipsized(
                canvas,
                &sub_txt,
                tx.round() as i32,
                (card_y + 90.0 * s).round() as i32,
                tw.round() as i32,
                (16.0 * s).round() as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 9.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.push_hit(cx, card_y, card_w, card_h, hit);
        }

        let cards_total_h = rows as f32 * card_h + rows.saturating_sub(1) as f32 * gap;
        cy += cards_total_h + 22.0 * s;

        // Section: Interface & Scaling
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.nav_appearance"),
            ui_font,
            c_accent,
            c_border,
        );

        // Row 1: Global UI Scale Slider (100% .. 200%, ticks + mono readout)
        let row_h = 60.0 * s;
        let cur_scale = st.config.ui_scale.unwrap_or(st.theme.typography.ui_scale);
        let cur_pct = (cur_scale * 100.0).round() as u32;
        let frac = ((cur_pct as f32 - 100.0) / 100.0).clamp(0.0, 1.0);
        let track_w = (w * 0.34).clamp(170.0 * s, 250.0 * s);
        let (sl_left, track_rect) = self.draw_slider(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            track_w,
            frac,
            &format!("{cur_pct}%"),
            &["100%", "125%", "150%", "175%", "200%"],
            SettingsHit::ScaleSlider,
            st.hovered == Some(&SettingsHit::ScaleSlider),
            c_bg,
            c_border,
            c_accent,
            c_muted,
            mono_font,
        );
        self.scale_slider_rect = Some(track_rect);
        let scale_title = vexel_i18n::tf(
            "settings.appearance.global_scale",
            &[("pct", &format!("{cur_pct}"))],
        );
        let scale_sub = vexel_i18n::t("settings.appearance.global_scale_sub");
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (sl_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&scale_title),
            Some(&scale_sub),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 2: System / App Color Scheme -> Design B Underline Tabs
        let row_h = 56.0 * s;
        let effective_app = st.config.color_scheme.resolve(st.theme.meta.appearance);
        let eff_lbl = match effective_app {
            Appearance::Dark => vexel_i18n::t("settings.appearance.color_scheme_eff_dark"),
            Appearance::Light => vexel_i18n::t("settings.appearance.color_scheme_eff_light"),
        };
        let cs_auto = vexel_i18n::t("settings.appearance.color_scheme_auto");
        let cs_dark = vexel_i18n::t("settings.appearance.color_scheme_dark");
        let cs_light = vexel_i18n::t("settings.appearance.color_scheme_light");
        let cs_items = [
            (
                cs_auto.as_str(),
                st.config.color_scheme == ColorSchemePreference::Auto,
                SettingsHit::SetColorScheme(ColorSchemePreference::Auto),
            ),
            (
                cs_dark.as_str(),
                st.config.color_scheme == ColorSchemePreference::Dark,
                SettingsHit::SetColorScheme(ColorSchemePreference::Dark),
            ),
            (
                cs_light.as_str(),
                st.config.color_scheme == ColorSchemePreference::Light,
                SettingsHit::SetColorScheme(ColorSchemePreference::Light),
            ),
        ];
        let tabs_left = self.draw_underline_tabs(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &cs_items,
            st.hovered,
            c_border,
            c_accent,
            c_text,
            c_text_sec,
            c_muted,
            ui_font,
        );
        let cs_title = vexel_i18n::t("settings.appearance.color_scheme_title");
        let cs_sub = vexel_i18n::tf(
            "settings.appearance.color_scheme_sub",
            &[("effective", &eff_lbl)],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (tabs_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            &cs_title,
            Some(&cs_sub),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 3: Cursor Theme -> Design B Searchable Dropdown (replaces 7 pills!)
        let row_h = 56.0 * s;
        let eff_cursor = st
            .theme
            .effective_cursor_theme(st.config.cursor_theme.as_deref());
        let cur_opts: [(Option<&str>, String); 7] = [
            (None, vexel_i18n::t("settings.appearance.cursor_theme_auto")),
            (Some("Bibata-Modern-Classic"), "Bibata Classic".to_string()),
            (Some("Bibata-Modern-Ice"), "Bibata Ice".to_string()),
            (
                Some("catppuccin-mocha-mauve-cursors"),
                "Catppuccin Mauve".to_string(),
            ),
            (
                Some("catppuccin-mocha-dark-cursors"),
                "Catppuccin Mocha".to_string(),
            ),
            (
                Some("catppuccin-latte-dark-cursors"),
                "Catppuccin Latte".to_string(),
            ),
            (Some("Adwaita"), "Adwaita".to_string()),
        ];
        let cur_display = cur_opts
            .iter()
            .find(|(val, _)| st.config.cursor_theme.as_deref() == *val)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| eff_cursor.clone());
        let dd_items: Vec<DropdownItem> = cur_opts
            .iter()
            .map(|(val, lbl)| DropdownItem {
                label: lbl.clone(),
                sub: if val.is_none() {
                    Some("Auto".into())
                } else {
                    None
                },
                selected: st.config.cursor_theme.as_deref() == *val,
                hit: SettingsHit::SetCursorTheme(val.map(str::to_string)),
            })
            .collect();
        let dd_w = 220.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;
        let dd_y = cy + (row_h - dd_h) * 0.5;
        let dd_hit = SettingsHit::ToggleDropdown(DropdownId::CursorTheme);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            dd_y,
            dd_w,
            dd_h,
            DropdownId::CursorTheme,
            &cur_display,
            st.open_dropdown == Some(DropdownId::CursorTheme),
            st.hovered == Some(&dd_hit),
            true,
            dd_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            ui_font,
        );
        let cur_title = vexel_i18n::t("settings.appearance.cursor_theme_title");
        let cur_sub = vexel_i18n::tf(
            "settings.appearance.cursor_theme_sub",
            &[("effective", &eff_cursor)],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (dd_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            &cur_title,
            Some(&cur_sub),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Section: Wallpaper & Theme Sync
        cy += 18.0 * s;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.appearance.custom_wallpaper"),
            ui_font,
            c_accent,
            c_border,
        );

        // Row 4: Custom Wallpaper
        let row_h = 54.0 * s;
        let btn_h = 28.0 * s;
        let btn_y = cy + (row_h - btn_h) * 0.5;
        let def_w = 104.0 * s;
        let pick_w = 114.0 * s;
        let def_x = x + w - def_w;
        let pick_x = def_x - 8.0 * s - pick_w;

        let default_wp = vexel_i18n::t("settings.appearance.default_wallpaper");
        let wp_label = st
            .config
            .wallpaper
            .as_deref()
            .and_then(|p| Path::new(p).file_name().and_then(|f| f.to_str()))
            .unwrap_or(&default_wp);
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (pick_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("settings.appearance.custom_wallpaper"),
            Some(wp_label),
            ui_font,
            c_text,
            c_muted,
        );
        let pick_hit = SettingsHit::PickWallpaper;
        self.draw_action_btn(
            canvas,
            text,
            s,
            pick_x,
            btn_y,
            pick_w,
            btn_h,
            &vexel_i18n::t("settings.appearance.choose_image"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&pick_hit),
            pick_hit,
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
        let clr_hit = SettingsHit::ClearWallpaper;
        self.draw_action_btn(
            canvas,
            text,
            s,
            def_x,
            btn_y,
            def_w,
            btn_h,
            &vexel_i18n::t("settings.appearance.default_btn"),
            if st.config.wallpaper.is_some() {
                ActionBtnStyle::Secondary
            } else {
                ActionBtnStyle::Ghost
            },
            st.hovered == Some(&clr_hit),
            clr_hit,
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
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 5: GTK/Qt/Portal Theme Sync
        let row_h = 54.0 * s;
        let sync_w = 166.0 * s;
        let sync_x = x + w - sync_w;
        let sync_y = cy + (row_h - btn_h) * 0.5;
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (sync_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("settings.appearance.theme_sync_title"),
            Some(&vexel_i18n::t("settings.appearance.theme_sync_sub")),
            ui_font,
            c_text,
            c_muted,
        );
        let sync_hit = SettingsHit::RunThemeSync;
        self.draw_action_btn(
            canvas,
            text,
            s,
            sync_x,
            sync_y,
            sync_w,
            btn_h,
            &vexel_i18n::t("settings.appearance.theme_sync_btn"),
            ActionBtnStyle::Success,
            st.hovered == Some(&sync_hit),
            sync_hit,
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
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
    }

    // =========================================================================
    // 2. FONTS (Schriftarten — replaces 2x4 paging pill grid with Searchable Dropdowns!)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_fonts(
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

        let mut cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            &vexel_i18n::t("settings.fonts.title"),
            &vexel_i18n::t("settings.fonts.subtitle"),
            ui_font,
            c_text,
            c_muted,
        );

        let cur_ui_font = st
            .config
            .fonts
            .ui_font
            .as_deref()
            .unwrap_or(&st.theme.typography.ui_font);
        let cur_mono_font = st
            .config
            .fonts
            .mono_font
            .as_deref()
            .unwrap_or(&st.theme.typography.mono_font);

        cy = self.render_font_section_b(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.fonts.ui_font_hdr"),
            &vexel_i18n::t("settings.fonts.theme_default"),
            &vexel_i18n::t("settings.fonts.ui_preview"),
            st.config.fonts.ui_font.as_deref(),
            cur_ui_font,
            st.config.fonts.ui_size,
            st.theme.typography.base_size,
            st.ui_fonts,
            false,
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

        cy += 18.0 * s;
        cy = self.render_font_section_b(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.fonts.mono_font_hdr"),
            &vexel_i18n::t("settings.fonts.theme_default"),
            &vexel_i18n::t("settings.fonts.mono_preview"),
            st.config.fonts.mono_font.as_deref(),
            cur_mono_font,
            st.config.fonts.mono_size,
            st.theme.typography.mono_size,
            st.mono_fonts,
            true,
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

        // Reset section
        cy += 18.0 * s;
        let row_h = 50.0 * s;
        let rst_w = 156.0 * s;
        let rst_h = 28.0 * s;
        let rst_x = x + w - rst_w;
        let rst_y = cy + (row_h - rst_h) * 0.5;
        let hint = vexel_i18n::t("settings.fonts.reset_hint");
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (rst_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("settings.fonts.reset_btn"),
            Some(&hint),
            ui_font,
            c_text,
            c_muted,
        );
        let rst_hit = SettingsHit::ResetFonts;
        self.draw_action_btn(
            canvas,
            text,
            s,
            rst_x,
            rst_y,
            rst_w,
            rst_h,
            &vexel_i18n::t("settings.fonts.reset_btn"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&rst_hit),
            rst_hit,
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
        self.draw_row_divider(canvas, x, cy + row_h - 1.0, w, c_border);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_font_section_b(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        header: &str,
        default_lbl: &str,
        preview_txt: &str,
        configured: Option<&str>,
        effective: &str,
        configured_size: Option<f32>,
        effective_size: f32,
        fonts: &[String],
        is_mono: bool,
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
        let mut cy = self.draw_section_header(
            canvas, text, s, x, y, w, header, ui_font, c_accent, c_border,
        );

        // Row 1: Font family searchable dropdown
        let row_h = 52.0 * s;
        let dd_id = if is_mono {
            DropdownId::MonoFont
        } else {
            DropdownId::UiFont
        };
        let mut items = Vec::with_capacity(fonts.len() + 1);
        items.push(DropdownItem {
            label: format!("{default_lbl} ({effective})"),
            sub: Some("Auto".into()),
            selected: configured.is_none(),
            hit: if is_mono {
                SettingsHit::SetGlobalMonoFont(None)
            } else {
                SettingsHit::SetGlobalUiFont(None)
            },
        });
        for f in fonts {
            items.push(DropdownItem {
                label: f.clone(),
                sub: None,
                selected: configured == Some(f.as_str()),
                hit: if is_mono {
                    SettingsHit::SetGlobalMonoFont(Some(f.clone()))
                } else {
                    SettingsHit::SetGlobalUiFont(Some(f.clone()))
                },
            });
        }
        let disp = match configured {
            Some(f) => f.to_string(),
            None => format!("{effective} ({default_lbl})"),
        };
        let dd_w = 240.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;
        let dd_y = cy + (row_h - dd_h) * 0.5;
        let dd_hit = SettingsHit::ToggleDropdown(dd_id);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            dd_y,
            dd_w,
            dd_h,
            dd_id,
            &disp,
            st.open_dropdown == Some(dd_id),
            st.hovered == Some(&dd_hit),
            true,
            items,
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
            header,
            Some(&vexel_i18n::tf(
                "settings.fonts.installed_count",
                &[("font", effective), ("count", &fonts.len().to_string())],
            )),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 2: Font Size connected stepper + optional Auto reset button
        let row_h = 48.0 * s;
        let sz_val = configured_size.unwrap_or(effective_size);
        let sz_lbl = format!("{sz_val:.1} pt");
        let dec_hit = if is_mono {
            SettingsHit::StepGlobalMonoSize(-5)
        } else {
            SettingsHit::StepGlobalUiSize(-5)
        };
        let inc_hit = if is_mono {
            SettingsHit::StepGlobalMonoSize(5)
        } else {
            SettingsHit::StepGlobalUiSize(5)
        };
        let mut ctrl_left = self.draw_stepper(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &sz_lbl,
            sz_val > 9.1,
            sz_val < 19.9,
            dec_hit,
            inc_hit,
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_text,
            c_muted,
            mono_font,
        );

        if configured_size.is_some() {
            let auto_hit = if is_mono {
                SettingsHit::StepGlobalMonoSize(0)
            } else {
                SettingsHit::StepGlobalUiSize(0)
            };
            let auto_w = 54.0 * s;
            let auto_x = ctrl_left - 8.0 * s - auto_w;
            let auto_y = cy + (row_h - 26.0 * s) * 0.5;
            self.draw_action_btn(
                canvas,
                text,
                s,
                auto_x,
                auto_y,
                auto_w,
                26.0 * s,
                &vexel_i18n::t("settings.fonts.size_auto"),
                ActionBtnStyle::Ghost,
                st.hovered == Some(&auto_hit),
                auto_hit,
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
            ctrl_left = auto_x;
        }
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (ctrl_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::t("ux.app_set_font_size"),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;

        // Live preview strip
        let pv_h = 38.0 * s;
        canvas.fill_rounded_rect(x, cy + 4.0 * s, w, pv_h, 5.0 * s, c_surface.with_alpha(95));
        canvas.stroke_rounded_rect(
            x,
            cy + 4.0 * s,
            w,
            pv_h,
            5.0 * s,
            1.0,
            c_border.with_alpha(120),
        );
        text.draw_text_ellipsized(
            canvas,
            preview_txt,
            (x + 12.0 * s).round() as i32,
            (cy + 4.0 * s).round() as i32,
            (w - 24.0 * s).round() as i32,
            pv_h.round() as i32,
            TextStyle {
                font_family: Some(effective),
                monospace: is_mono,
                size: sz_val.clamp(9.0, 20.0) * s,
                bold: false,
                color: c_text,
                align: TextAlign::Left,
            },
        );
        let end_y = cy + pv_h + 12.0 * s;
        self.draw_row_divider(canvas, x, end_y - 1.0, w, c_border);
        end_y
    }

    // =========================================================================
    // 3. DISPLAYS (Bildschirme)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_displays(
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

        let disp_title = vexel_i18n::t("settings.displays.title");
        text.draw_text_ellipsized(
            canvas,
            &disp_title,
            x.round() as i32,
            y.round() as i32,
            (w - 150.0 * s).round() as i32,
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
        let ref_hit = SettingsHit::RefreshOutputs;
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
            c_err,
            ui_font,
        );

        // Visual Multi-Monitor Arrangement Canvas (crisp Design B container)
        let map_y = y + 38.0 * s;
        let map_h = 140.0 * s;
        canvas.fill_rounded_rect(x, map_y, w, map_h, 6.0 * s, c_surface.with_alpha(95));
        canvas.stroke_rounded_rect(x, map_y, w, map_h, 6.0 * s, 1.0, c_border);

        if st.outputs.is_empty() {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.displays.no_outputs"),
                x as i32,
                map_y as i32,
                w as i32,
                map_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        } else {
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for o in st.outputs {
                min_x = min_x.min(o.x);
                min_y = min_y.min(o.y);
                max_x = max_x.max(o.x + o.logical_width.max(320));
                max_y = max_y.max(o.y + o.logical_height.max(200));
            }
            let span_w = (max_x - min_x).max(1) as f32;
            let span_h = (max_y - min_y).max(1) as f32;
            let pad = 22.0 * s;
            let fit = ((w - pad * 2.0) / span_w).min((map_h - pad * 2.0) / span_h);
            let ox = x + (w - span_w * fit) * 0.5;
            let oy = map_y + (map_h - span_h * fit) * 0.5;

            for (idx, o) in st.outputs.iter().enumerate() {
                let rx = ox + (o.x - min_x) as f32 * fit + 4.0 * s;
                let ry = oy + (o.y - min_y) as f32 * fit + 4.0 * s;
                let rw = (o.logical_width.max(320) as f32 * fit - 8.0 * s).max(84.0 * s);
                let rh = (o.logical_height.max(200) as f32 * fit - 8.0 * s).max(56.0 * s);
                let sel = idx == st.selected_output;
                let hit = SettingsHit::SelectOutput(idx);
                let hov = st.hovered == Some(&hit);

                canvas.fill_rounded_rect(
                    rx,
                    ry,
                    rw,
                    rh,
                    5.0 * s,
                    if sel {
                        c_accent.with_alpha(38)
                    } else if hov {
                        c_surface
                    } else {
                        c_bg
                    },
                );
                canvas.stroke_rounded_rect(
                    rx,
                    ry,
                    rw,
                    rh,
                    5.0 * s,
                    if sel { 1.6 * s } else { 1.0 },
                    if sel { c_accent } else { c_border },
                );
                let mon_hdr = if o.primary {
                    format!("★ {} ({})", o.name, idx + 1)
                } else {
                    format!("{} ({})", o.name, idx + 1)
                };
                text.draw_text(
                    canvas,
                    &mon_hdr,
                    (rx + 6.0 * s) as i32,
                    (ry + rh * 0.22) as i32,
                    (rw - 12.0 * s) as i32,
                    (20.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        bold: true,
                        color: if sel { c_accent } else { c_text },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                text.draw_text(
                    canvas,
                    &format!("{}×{} @ {:.0}%", o.width, o.height, o.scale * 100.0),
                    (rx + 6.0 * s) as i32,
                    (ry + rh * 0.54) as i32,
                    (rw - 12.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        color: c_text_sec,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                self.push_hit(rx, ry, rw, rh, hit);
            }
        }

        let mut cy = map_y + map_h + 18.0 * s;

        // Selected Monitor Section
        if let Some(out) = st.outputs.get(st.selected_output) {
            let hz = out.refresh_mhz as f32 / 1000.0;
            let override_scale = st.config.output_scales.get(&out.name).copied();
            let sec_hdr =
                vexel_i18n::tf("settings.displays.selected_monitor", &[("name", &out.name)]);
            cy = self.draw_section_header(
                canvas, text, s, x, cy, w, &sec_hdr, ui_font, c_accent, c_border,
            );

            // Row 1: Primary display switch + metrics
            let metrics = vexel_i18n::tf(
                "settings.displays.monitor_metrics",
                &[
                    ("pw", &out.width.to_string()),
                    ("ph", &out.height.to_string()),
                    ("hz", &vexel_i18n::format_decimal(hz as f64, 1)),
                    ("lw", &out.logical_width.to_string()),
                    ("lh", &out.logical_height.to_string()),
                    ("x", &out.x.to_string()),
                    ("y", &out.y.to_string()),
                ],
            );
            let prim_title = if out.primary {
                vexel_i18n::t("settings.displays.primary_active")
            } else {
                vexel_i18n::t("settings.displays.set_primary")
            };
            cy = self.draw_switch_row(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                &prim_title,
                Some(&metrics),
                out.primary,
                SettingsHit::SetOutputPrimary,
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

            // Row 2: Resolution & Refresh Rate Searchable Dropdown (ALL available modes!)
            if !out.available_modes.is_empty() {
                let row_h = 52.0 * s;
                let cur_mode_lbl = format!("{}×{}  {:.1} Hz", out.width, out.height, hz);
                let items: Vec<DropdownItem> = out
                    .available_modes
                    .iter()
                    .map(|m| {
                        let m_hz = m.refresh_mhz as f32 / 1000.0;
                        let is_cur = m.width == out.width
                            && m.height == out.height
                            && (m.refresh_mhz - out.refresh_mhz).abs() <= 1000;
                        DropdownItem {
                            label: format!("{}×{}", m.width, m.height),
                            sub: Some(format!("{m_hz:.1} Hz")),
                            selected: is_cur,
                            hit: SettingsHit::SetOutputMode(m.width, m.height, m.refresh_mhz),
                        }
                    })
                    .collect();
                let dd_w = 210.0 * s;
                let dd_h = 28.0 * s;
                let dd_x = x + w - dd_w;
                let dd_y = cy + (row_h - dd_h) * 0.5;
                let dd_hit = SettingsHit::ToggleDropdown(DropdownId::OutputMode);
                self.draw_select_field(
                    canvas,
                    text,
                    s,
                    dd_x,
                    dd_y,
                    dd_w,
                    dd_h,
                    DropdownId::OutputMode,
                    &cur_mode_lbl,
                    st.open_dropdown == Some(DropdownId::OutputMode),
                    st.hovered == Some(&dd_hit),
                    true,
                    items,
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
                    vexel_i18n::t("settings.displays.resolution").trim_end_matches(':'),
                    None,
                    ui_font,
                    c_text,
                    c_muted,
                );
                cy += row_h;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }

            // Row 3: Per-Monitor Scale Dropdown (replaces 7 pills!)
            let row_h = 54.0 * s;
            let auto_lbl = vexel_i18n::t("settings.displays.auto");
            let scale_opts: [(u32, String); 7] = [
                (0, auto_lbl.clone()),
                (100, "100%".into()),
                (115, "115%".into()),
                (125, "125%".into()),
                (150, "150%".into()),
                (175, "175%".into()),
                (200, "200%".into()),
            ];
            let scale_disp = match override_scale {
                None => format!("{auto_lbl} ({:.0}%)", out.scale * 100.0),
                Some(sc) => format!("{:.0}%", sc * 100.0),
            };
            let items: Vec<DropdownItem> = scale_opts
                .iter()
                .map(|(val, lbl)| {
                    let active = match (*val, override_scale) {
                        (0, None) => true,
                        (v, Some(sc)) if v > 0 => ((sc * 100.0).round() as u32).abs_diff(v) <= 2,
                        _ => false,
                    };
                    DropdownItem {
                        label: lbl.clone(),
                        sub: None,
                        selected: active,
                        hit: SettingsHit::SetOutputScale(*val),
                    }
                })
                .collect();
            let dd_w = 180.0 * s;
            let dd_h = 28.0 * s;
            let dd_x = x + w - dd_w;
            let dd_y = cy + (row_h - dd_h) * 0.5;
            let dd_hit = SettingsHit::ToggleDropdown(DropdownId::OutputScale);
            self.draw_select_field(
                canvas,
                text,
                s,
                dd_x,
                dd_y,
                dd_w,
                dd_h,
                DropdownId::OutputScale,
                &scale_disp,
                st.open_dropdown == Some(DropdownId::OutputScale),
                st.hovered == Some(&dd_hit),
                false,
                items,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_text,
                c_muted,
                ui_font,
            );
            let mode_txt = if let Some(sc) = override_scale {
                vexel_i18n::tf(
                    "settings.displays.override_active",
                    &[("pct", &format!("{:.0}", sc * 100.0))],
                )
            } else {
                vexel_i18n::tf(
                    "settings.displays.scale_global",
                    &[("pct", &format!("{:.0}", out.scale * 100.0))],
                )
            };
            self.draw_row_info(
                canvas,
                text,
                s,
                x,
                cy,
                (dd_x - x - 16.0 * s).max(100.0 * s),
                row_h,
                &vexel_i18n::t("settings.displays.monitor_scale"),
                Some(&mode_txt),
                ui_font,
                c_text,
                c_muted,
            );
            cy += row_h;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

            // Row 4: Rotation Underline Tabs (0° / 90° / 180° / 270°)
            let row_h = 48.0 * s;
            let rot_items = [
                (
                    "0°",
                    out.transform == OutputTransform::Normal,
                    SettingsHit::SetOutputTransform(OutputTransform::Normal),
                ),
                (
                    "90°",
                    out.transform == OutputTransform::Rotate90,
                    SettingsHit::SetOutputTransform(OutputTransform::Rotate90),
                ),
                (
                    "180°",
                    out.transform == OutputTransform::Rotate180,
                    SettingsHit::SetOutputTransform(OutputTransform::Rotate180),
                ),
                (
                    "270°",
                    out.transform == OutputTransform::Rotate270,
                    SettingsHit::SetOutputTransform(OutputTransform::Rotate270),
                ),
            ];
            let tabs_left = self.draw_underline_tabs(
                canvas,
                text,
                s,
                x + w,
                cy,
                row_h,
                &rot_items,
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
                row_h,
                vexel_i18n::t("settings.displays.rotation").trim_end_matches(':'),
                None,
                ui_font,
                c_text,
                c_muted,
            );
            cy += row_h;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

            // Row 5 (multi-monitor): Arrangement quick action buttons
            if st.outputs.len() > 1 {
                let row_h = 50.0 * s;
                let places = [
                    ((-1, 0), vexel_i18n::t("settings.displays.pos_left")),
                    ((1, 0), vexel_i18n::t("settings.displays.pos_right")),
                    ((0, -1), vexel_i18n::t("settings.displays.pos_above")),
                    ((0, 1), vexel_i18n::t("settings.displays.pos_below")),
                    ((0, 0), vexel_i18n::t("settings.displays.pos_reset")),
                ];
                let bw = 64.0 * s;
                let bgap = 6.0 * s;
                let total_bw = places.len() as f32 * bw + (places.len() - 1) as f32 * bgap;
                let mut ax = x + w - total_bw;
                let by = cy + (row_h - 26.0 * s) * 0.5;
                for ((dx, dy), lbl) in places {
                    let hit = SettingsHit::PlaceOutput(dx, dy);
                    self.draw_action_btn(
                        canvas,
                        text,
                        s,
                        ax,
                        by,
                        bw,
                        26.0 * s,
                        &lbl,
                        if dx == 0 && dy == 0 {
                            ActionBtnStyle::Ghost
                        } else {
                            ActionBtnStyle::Secondary
                        },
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
                    ax += bw + bgap;
                }
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (x + w - total_bw - x - 12.0 * s).max(80.0 * s),
                    row_h,
                    &vexel_i18n::t("settings.displays.position"),
                    None,
                    ui_font,
                    c_text,
                    c_muted,
                );
                cy += row_h;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Night-Light & VRR Section
        cy += 18.0 * s;
        let nl_sec = clean_label(&vexel_i18n::t("settings.displays.night_light_on")).to_string();
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &format!("{nl_sec} & VRR"),
            ui_font,
            c_accent,
            c_border,
        );

        // Night Light Switch
        let nl_desc = vexel_i18n::t(match st.night_light_method {
            Some(NightLightMethod::Shader) => "settings.displays.night_light_shader",
            Some(NightLightMethod::Unsupported) => "settings.displays.night_light_unsupported",
            Some(NightLightMethod::Hardware) | None => "settings.displays.night_light_desc",
        });
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &nl_sec,
            Some(&nl_desc),
            st.config.night_light_enabled,
            SettingsHit::ToggleNightLight,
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

        // Night Light Color Temp Slider (2500K .. 6500K)
        let row_h = 58.0 * s;
        let temp = st.config.night_light_temp_k.clamp(2500, 6500);
        let frac = (temp as f32 - 2500.0) / 4000.0;
        let track_w = (w * 0.34).clamp(160.0 * s, 240.0 * s);
        let (sl_left, tr) = self.draw_slider(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            track_w,
            frac,
            &format!("{temp}K"),
            &["2500K", "3500K", "4500K", "5500K", "6500K"],
            SettingsHit::NightLightSlider,
            st.hovered == Some(&SettingsHit::NightLightSlider),
            c_bg,
            c_border,
            c_accent,
            c_muted,
            mono_font,
        );
        self.night_slider_rect = Some(tr);
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (sl_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            &vexel_i18n::tf(
                "settings.displays.night_light_temp",
                &[("temp", &temp.to_string())],
            ),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // VRR Mode Underline Tabs
        let row_h = 54.0 * s;
        let v_off = vexel_i18n::t("settings.displays.vrr_off");
        let v_od = vexel_i18n::t("settings.displays.vrr_on_demand");
        let v_al = vexel_i18n::t("settings.displays.vrr_always");
        let vrr_items = [
            (
                v_off.as_str(),
                st.config.vrr == VrrMode::Off,
                SettingsHit::SetVrrMode(VrrMode::Off),
            ),
            (
                v_od.as_str(),
                st.config.vrr == VrrMode::OnDemand,
                SettingsHit::SetVrrMode(VrrMode::OnDemand),
            ),
            (
                v_al.as_str(),
                st.config.vrr == VrrMode::Always,
                SettingsHit::SetVrrMode(VrrMode::Always),
            ),
        ];
        let tabs_left = self.draw_underline_tabs(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &vrr_items,
            st.hovered,
            c_border,
            c_accent,
            c_text,
            c_text_sec,
            c_muted,
            ui_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (tabs_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&vexel_i18n::t("settings.displays.vrr_label")),
            Some(&vexel_i18n::t("settings.displays.vrr_desc")),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
    }

    // =========================================================================
    // 4. INPUT (Eingabe: Tastatur & Maus/Touchpad)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_input(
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

        let mut cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            &vexel_i18n::t("settings.input.title"),
            &vexel_i18n::t("settings.input.subtitle"),
            ui_font,
            c_text,
            c_muted,
        );

        let kb = &st.config.input.keyboard;
        let active_lbl = KbLayout::of(kb).code();
        let kb_hdr = vexel_i18n::tf("settings.input.keyboard_hdr", &[("active", &active_lbl)]);

        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            clean_label(&kb_hdr),
            ui_font,
            c_accent,
            c_border,
        );

        // Row 1: Keyboard Layout Dropdown
        let row_h = 54.0 * s;
        let current = KbLayout::of(kb);
        let cur_lay_lbl = current.label();
        let items: Vec<DropdownItem> = keyboard::choices(&current, st.other_layouts)
            .into_iter()
            .map(|lay| DropdownItem {
                label: lay.label(),
                sub: Some(lay.code()),
                selected: lay.same_as(&current),
                hit: SettingsHit::SetKbLayout(lay),
            })
            .collect();
        let dd_w = 210.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;
        let dd_y = cy + (row_h - dd_h) * 0.5;
        let dd_hit = SettingsHit::ToggleDropdown(DropdownId::KbLayout);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            dd_y,
            dd_w,
            dd_h,
            DropdownId::KbLayout,
            &cur_lay_lbl,
            st.open_dropdown == Some(DropdownId::KbLayout),
            st.hovered == Some(&dd_hit),
            true,
            items,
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
            clean_label(&kb_hdr),
            Some(&vexel_i18n::t("settings.input.keyboard_desc")),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 2: Repeat Delay connected stepper
        let row_h = 48.0 * s;
        let delay_left = self.draw_stepper(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &format!("{} ms", kb.repeat_delay),
            kb.repeat_delay > 150,
            kb.repeat_delay < 1000,
            SettingsHit::StepRepeatDelay(-50),
            SettingsHit::StepRepeatDelay(50),
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_text,
            c_muted,
            mono_font,
        );
        let rd_lbl = vexel_i18n::tf(
            "settings.input.repeat_delay",
            &[("ms", &kb.repeat_delay.to_string())],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (delay_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&rd_lbl),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 3: Repeat Rate connected stepper
        let row_h = 48.0 * s;
        let rate_left = self.draw_stepper(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &format!("{} /s", kb.repeat_rate),
            kb.repeat_rate > 5,
            kb.repeat_rate < 100,
            SettingsHit::StepRepeatRate(-5),
            SettingsHit::StepRepeatRate(5),
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_text,
            c_muted,
            mono_font,
        );
        let rr_lbl = vexel_i18n::tf(
            "settings.input.repeat_rate",
            &[("rate", &kb.repeat_rate.to_string())],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (rate_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&rr_lbl),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 4: Caps Lock -> Escape Switch
        let caps_on = kb.options.split(',').any(|o| o.trim() == "caps:escape");
        let caps_lbl = vexel_i18n::t("settings.input.caps_esc_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            clean_label(&caps_lbl),
            None,
            caps_on,
            SettingsHit::ToggleCapsEscape,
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

        // Section: Pointer & Touchpad
        cy += 18.0 * s;
        let ptr = &st.config.input.pointer;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.input.pointer_hdr"),
            ui_font,
            c_accent,
            c_border,
        );

        let tap_lbl = vexel_i18n::t("settings.input.tap_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            clean_label(&tap_lbl),
            Some(&vexel_i18n::t("settings.input.tap_desc")),
            ptr.tap_to_click,
            SettingsHit::ToggleTapToClick,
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

        let nat_lbl = vexel_i18n::t("settings.input.natural_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            clean_label(&nat_lbl),
            Some(&vexel_i18n::t("settings.input.natural_desc")),
            ptr.natural_scroll,
            SettingsHit::ToggleNaturalScroll,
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

        // Acceleration Profile -> Underline Tabs (Adaptive | Flat)
        let row_h = 48.0 * s;
        let p_adap = vexel_i18n::t("settings.input.profile_adaptive");
        let p_flat = vexel_i18n::t("settings.input.profile_flat");
        let adap_short = p_adap.split(':').nth(1).unwrap_or(&p_adap).trim();
        let flat_short = p_flat.split(':').nth(1).unwrap_or(&p_flat).trim();
        let prof_items = [
            (adap_short, !ptr.flat_accel, SettingsHit::ToggleFlatAccel),
            (flat_short, ptr.flat_accel, SettingsHit::ToggleFlatAccel),
        ];
        let tabs_left = self.draw_underline_tabs(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &prof_items,
            st.hovered,
            c_border,
            c_accent,
            c_text,
            c_text_sec,
            c_muted,
            ui_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (tabs_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&p_adap),
            Some(&vexel_i18n::t("settings.input.profile_desc")),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Pointer Speed Slider (-1.00 .. +1.00) + subtle 0.0 reset button
        let row_h = 58.0 * s;
        let frac = ((ptr.accel_speed as f32 + 1.0) * 0.5).clamp(0.0, 1.0);
        let track_w = (w * 0.30).clamp(140.0 * s, 210.0 * s);
        let mut right_x = x + w;
        if ptr.accel_speed.abs() >= 0.01 {
            let z_w = 42.0 * s;
            let z_hit = SettingsHit::StepAccelSpeed(0);
            self.draw_action_btn(
                canvas,
                text,
                s,
                right_x - z_w,
                cy + (row_h - 26.0 * s) * 0.5,
                z_w,
                26.0 * s,
                "0.0",
                ActionBtnStyle::Ghost,
                st.hovered == Some(&z_hit),
                z_hit,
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
            right_x -= z_w + 6.0 * s;
        }
        let (sl_left, tr) = self.draw_slider(
            canvas,
            text,
            s,
            right_x,
            cy,
            row_h,
            track_w,
            frac,
            &format!("{:+.2}", ptr.accel_speed),
            &["-1.0", "0.0", "+1.0"],
            SettingsHit::AccelSlider,
            st.hovered == Some(&SettingsHit::AccelSlider),
            c_bg,
            c_border,
            c_accent,
            c_muted,
            mono_font,
        );
        self.accel_slider_rect = Some(tr);
        let sp_lbl = vexel_i18n::tf(
            "settings.input.pointer_speed",
            &[("speed", &format!("{:+.2}", ptr.accel_speed))],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (sl_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&sp_lbl),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
    }

    // =========================================================================
    // 5. DESKTOP & TASKBAR
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_desktop(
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

        let mut cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            &vexel_i18n::t("settings.desktop.title"),
            &vexel_i18n::t("settings.desktop.subtitle"),
            ui_font,
            c_text,
            c_muted,
        );

        // Section: Window Management
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.nav_desktop"),
            ui_font,
            c_accent,
            c_border,
        );

        let ffm_title = vexel_i18n::t("settings.desktop.ffm_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            clean_label(&ffm_title),
            Some(&vexel_i18n::t("settings.desktop.ffm_desc")),
            st.config.focus_follows_mouse,
            SettingsHit::ToggleFocusFollowsMouse,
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

        // Virtual Desktops -> Connected Stepper [ − | 4 | + ] (replaces 6 pills!)
        let row_h = 54.0 * s;
        let cur_d = st.config.desktops.clamp(1, 9);
        let st_left = self.draw_stepper(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &cur_d.to_string(),
            cur_d > 1,
            cur_d < 9,
            SettingsHit::SetDesktopCount(cur_d.saturating_sub(1).max(1)),
            SettingsHit::SetDesktopCount((cur_d + 1).min(9)),
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_text,
            c_muted,
            mono_font,
        );
        let vd_title = vexel_i18n::tf(
            "settings.desktop.virtual_desktops",
            &[("count", &cur_d.to_string())],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (st_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&vd_title),
            Some(&vexel_i18n::t("settings.desktop.desktops_desc")),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Section: Taskbar
        cy += 18.0 * s;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.desktop.taskbar_hdr"),
            ui_font,
            c_accent,
            c_border,
        );

        let tb = &st.config.taskbar;
        for (raw_lbl, val, hit) in [
            (
                vexel_i18n::t("settings.desktop.tb_desktops_on"),
                tb.show_desktops,
                SettingsHit::ToggleTaskbarDesktops,
            ),
            (
                vexel_i18n::t("settings.desktop.tb_search_on"),
                tb.show_search,
                SettingsHit::ToggleTaskbarSearch,
            ),
            (
                vexel_i18n::t("settings.desktop.tb_telemetry_on"),
                tb.show_telemetry,
                SettingsHit::ToggleTaskbarTelemetry,
            ),
            (
                vexel_i18n::t("settings.desktop.tb_date_on"),
                tb.show_date,
                SettingsHit::ToggleTaskbarDate,
            ),
            (
                vexel_i18n::t("settings.desktop.tb_sliver_on"),
                tb.show_desktop_sliver,
                SettingsHit::ToggleTaskbarSliver,
            ),
        ] {
            cy = self.draw_switch_row(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                clean_label(&raw_lbl),
                None,
                val,
                hit,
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
        }

        // Keyboard layout indicator -> Underline Tabs (Auto | Always | Never)
        let row_h = 48.0 * s;
        let kb_a = vexel_i18n::t("settings.desktop.tb_kb_auto");
        let kb_i = vexel_i18n::t("settings.desktop.tb_kb_always");
        let kb_n = vexel_i18n::t("settings.desktop.tb_kb_never");
        let kb_items = [
            (
                kb_a.as_str(),
                tb.show_keyboard_layout == KeyboardLayoutVisibility::Auto,
                SettingsHit::SetTaskbarKbLayout(KeyboardLayoutVisibility::Auto),
            ),
            (
                kb_i.as_str(),
                tb.show_keyboard_layout == KeyboardLayoutVisibility::Always,
                SettingsHit::SetTaskbarKbLayout(KeyboardLayoutVisibility::Always),
            ),
            (
                kb_n.as_str(),
                tb.show_keyboard_layout == KeyboardLayoutVisibility::Never,
                SettingsHit::SetTaskbarKbLayout(KeyboardLayoutVisibility::Never),
            ),
        ];
        let tabs_left = self.draw_underline_tabs(
            canvas,
            text,
            s,
            x + w,
            cy,
            row_h,
            &kb_items,
            st.hovered,
            c_border,
            c_accent,
            c_text,
            c_text_sec,
            c_muted,
            ui_font,
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (tabs_left - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&vexel_i18n::t("settings.desktop.tb_kb_layout")),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Section: Window Rules
        cy += 18.0 * s;
        let rules_hdr = vexel_i18n::tf(
            "settings.desktop.window_rules",
            &[("count", &st.config.window_rules.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &rules_hdr, ui_font, c_accent, c_border,
        );

        let presets: [(u8, &str); 3] = [
            (0, "+ pavucontrol (Center)"),
            (1, "+ vexel-taskmgr (Desk 2)"),
            (2, "+ vexel-clip (Sticky)"),
        ];
        let mut px = x;
        let py = cy + 10.0 * s;
        let pw = ((w - 16.0 * s) / 3.0).clamp(130.0 * s, 185.0 * s);
        for (pid, lbl) in presets {
            let hit = SettingsHit::AddPresetRule(pid);
            self.draw_action_btn(
                canvas,
                text,
                s,
                px,
                py,
                pw,
                26.0 * s,
                lbl,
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
                mono_font,
            );
            px += pw + 8.0 * s;
        }
        cy = py + 38.0 * s;

        if st.config.window_rules.is_empty() {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.desktop.no_rules"),
                x as i32,
                cy as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 30.0 * s);
        } else {
            for (idx, rule) in st.config.window_rules.iter().enumerate() {
                let rh = 34.0 * s;
                let summary = describe_window_rule(rule);
                text.draw_text_ellipsized(
                    canvas,
                    &summary,
                    x as i32,
                    cy as i32,
                    (w - 44.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.2 * s,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let del_hit = SettingsHit::DeleteWindowRule(idx);
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 28.0 * s,
                    cy + (rh - 24.0 * s) * 0.5,
                    28.0 * s,
                    24.0 * s,
                    "×",
                    ActionBtnStyle::Danger,
                    st.hovered == Some(&del_hit),
                    del_hit,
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
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }
    }

    // =========================================================================
    // 6. KEYBINDS (Tastenkürzel)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_keybinds(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        st: &UiState<'_>,
        new_cmd_input: &mut TextInput,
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
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            &vexel_i18n::t("settings.keybinds.title"),
            &vexel_i18n::t("settings.keybinds.add_hint"),
            ui_font,
            c_text,
            c_muted,
        );

        // Composer strip (flat hairline row, no heavy box)
        let rh = 30.0 * s;
        let cap_new = st.capturing_row == Some(None);
        let gap = 8.0 * s;
        let spawn = st.new_action_kind == NewActionKind::Spawn;
        let add_btn_w = 96.0 * s;
        // In a narrow window the shortcut and the action share the row, and what does not
        // fit next to them goes below.
        let combo_w = (148.0 * s).min((w - gap) * 0.5);
        let kind_w = (152.0 * s).min(w - gap - combo_w);
        let cmd_min_w = if spawn { 160.0 * s + gap } else { 0.0 };
        let one_row = combo_w + gap + kind_w + gap + cmd_min_w + add_btn_w <= w;
        let combo_lbl = if cap_new {
            vexel_i18n::t("settings.keybinds.press_key")
        } else if st.new_combo_label.is_empty() {
            vexel_i18n::t("settings.keybinds.choose_combo")
        } else {
            st.new_combo_label.to_string()
        };
        let cap_hit = SettingsHit::StartCaptureNew;
        let cap_hov = st.hovered == Some(&cap_hit);
        canvas.fill_rounded_rect(
            x,
            cy,
            combo_w,
            rh,
            5.0 * s,
            if cap_new {
                c_warn.with_alpha(40)
            } else if cap_hov {
                c_surface
            } else {
                c_bg
            },
        );
        canvas.stroke_rounded_rect(
            x,
            cy,
            combo_w,
            rh,
            5.0 * s,
            if cap_new { 1.4 * s } else { 1.0 },
            if cap_new {
                c_warn
            } else if cap_hov {
                c_muted
            } else {
                c_border
            },
        );
        text.draw_text_ellipsized(
            canvas,
            &combo_lbl,
            (x + 6.0 * s) as i32,
            cy as i32,
            (combo_w - 12.0 * s) as i32,
            rh as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.2 * s,
                bold: cap_new,
                color: if cap_new { c_warn } else { c_text },
                align: TextAlign::Center,
            },
        );
        self.push_hit(x, cy, combo_w, rh, cap_hit);

        // Action Kind Dropdown (replaces blind cycler button!)
        let kind_x = x + combo_w + gap;
        let kind_items: Vec<DropdownItem> = NewActionKind::ALL
            .iter()
            .map(|&k| DropdownItem {
                label: k.label(),
                sub: None,
                selected: st.new_action_kind == k,
                hit: SettingsHit::SetNewActionKind(k),
            })
            .collect();
        let kind_dd_hit = SettingsHit::ToggleDropdown(DropdownId::NewKeybindKind);
        self.draw_select_field(
            canvas,
            text,
            s,
            kind_x,
            cy,
            kind_w,
            rh,
            DropdownId::NewKeybindKind,
            &st.new_action_kind.label(),
            st.open_dropdown == Some(DropdownId::NewKeybindKind),
            st.hovered == Some(&kind_dd_hit),
            false,
            kind_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            ui_font,
        );

        let (cmd_x, cy) = if one_row {
            (kind_x + kind_w + gap, cy)
        } else {
            (x, cy + rh + gap)
        };
        let add_btn_x = x + w - add_btn_w;
        if spawn {
            let cmd_w = add_btn_x - cmd_x - gap;
            new_cmd_input.focused = st.focused_field == Some(TextField::NewCommand);
            let ph = vexel_i18n::t("settings.keybinds.cmd_placeholder");
            let draw_res = new_cmd_input.render(
                canvas,
                text,
                cmd_x,
                cy,
                cmd_w,
                rh,
                s,
                st.theme,
                &ph,
                11.5 * s,
                None,
            );
            self.push_hit(
                cmd_x,
                cy,
                cmd_w,
                rh,
                SettingsHit::FocusField(TextField::NewCommand),
            );
            if let Some(r) = draw_res.action_rect {
                let hit = SettingsHit::FieldButton(TextField::NewCommand);
                self.push_hit(r.x, r.y, r.w, r.h, hit);
            }
        }

        let add_hit = SettingsHit::AddKeybind;
        self.draw_action_btn(
            canvas,
            text,
            s,
            add_btn_x,
            cy,
            add_btn_w,
            rh,
            &vexel_i18n::t("settings.keybinds.add_btn"),
            ActionBtnStyle::Primary,
            st.hovered == Some(&add_hit),
            add_hit,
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

        // Scrollable Hairline Table
        let tbl_y = cy + rh + 14.0 * s;
        canvas.fill_rect(x, tbl_y, w, 1.0, c_border.with_alpha(150));
        let tbl_h = (y + h - tbl_y).max(80.0);
        let row_h = KB_ROW_H * s;
        let vis = (((tbl_h - 4.0 * s) / row_h).floor() as usize).max(1);
        self.kb_visible_rows = vis;

        let total = st.config.keybinds.len();
        let start = st.kb_scroll.min(total.saturating_sub(vis));
        let end = (start + vis).min(total);

        for (slot, idx) in (start..end).enumerate() {
            let bind = &st.config.keybinds[idx];
            let by = tbl_y + 2.0 * s + slot as f32 * row_h;

            let is_capturing = st.capturing_row == Some(Some(idx));
            let combo_txt = if is_capturing {
                vexel_i18n::t("settings.keybinds.press_key")
            } else {
                bind.combo_string()
            };
            let chip_w = 166.0 * s;
            let chip_h = 24.0 * s;
            let chip_y = by + (row_h - chip_h) * 0.5;
            let rec_hit = SettingsHit::RecaptureRow(idx);
            let rec_hov = st.hovered == Some(&rec_hit);
            canvas.fill_rounded_rect(
                x,
                chip_y,
                chip_w,
                chip_h,
                4.5 * s,
                if is_capturing {
                    c_warn.with_alpha(38)
                } else if rec_hov {
                    c_surface
                } else {
                    c_surface.with_alpha(95)
                },
            );
            canvas.stroke_rounded_rect(
                x,
                chip_y,
                chip_w,
                chip_h,
                4.5 * s,
                1.0,
                if is_capturing {
                    c_warn
                } else if rec_hov {
                    c_muted
                } else {
                    c_border.with_alpha(150)
                },
            );
            text.draw_text_ellipsized(
                canvas,
                &combo_txt,
                (x + 6.0 * s) as i32,
                chip_y as i32,
                (chip_w - 12.0 * s) as i32,
                chip_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 10.8 * s,
                    bold: is_capturing,
                    color: if is_capturing { c_warn } else { c_text },
                    align: TextAlign::Center,
                },
            );
            self.push_hit(x, chip_y, chip_w, chip_h, rec_hit);

            let del_w = 64.0 * s;
            let del_x = x + w - del_w - 12.0 * s;
            let act_x = x + chip_w + 14.0 * s;
            let act_w = (del_x - act_x - 10.0 * s).max(60.0);
            let act_desc = describe_action(&bind.action);
            text.draw_text_ellipsized(
                canvas,
                &act_desc,
                act_x as i32,
                by as i32,
                act_w as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_text_sec,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            let del_hit = SettingsHit::DeleteRow(idx);
            self.draw_action_btn(
                canvas,
                text,
                s,
                del_x,
                chip_y,
                del_w,
                chip_h,
                &vexel_i18n::t("settings.keybinds.delete_short"),
                ActionBtnStyle::Danger,
                st.hovered == Some(&del_hit),
                del_hit,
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
            canvas.fill_rect(
                x,
                by + row_h - 1.0,
                w - 10.0 * s,
                1.0,
                c_border.with_alpha(80),
            );
        }

        if total > vis {
            let sw = 5.0 * s;
            let sx = x + w - sw;
            if let Some(sb) = ScrollbarMetrics::compute(
                sx,
                tbl_y + 4.0 * s,
                sw,
                (tbl_h - 8.0 * s).max(20.0),
                total,
                vis,
                start,
                24.0 * s,
            ) {
                sb.render(
                    canvas,
                    self.hovered_scrollbar,
                    st.dragging_scrollbar,
                    st.theme,
                );
                self.kb_scrollbar = Some(sb);
            }
        }
    }

    // =========================================================================
    // 7. SYSTEM (System & Sprache)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_system(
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

        let mut cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            &vexel_i18n::t("settings.system.title"),
            "",
            ui_font,
            c_text,
            c_muted,
        );

        // Section: Language & Security
        let cur_meta = vexel_i18n::current_meta();
        let lang_hdr = vexel_i18n::tf(
            "settings.system.language_hdr",
            &[("name", &cur_meta.name), ("code", &cur_meta.code)],
        );
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            clean_label(&lang_hdr),
            ui_font,
            c_accent,
            c_border,
        );

        // Row 1: Locale Searchable Dropdown
        let row_h = 54.0 * s;
        let configured_loc = st.config.locale.as_deref().unwrap_or("auto");
        let auto_lbl = vexel_i18n::t("settings.system.language_auto");
        let is_auto = configured_loc.eq_ignore_ascii_case("auto") || configured_loc.is_empty();
        let mut loc_items = vec![DropdownItem {
            label: auto_lbl.clone(),
            sub: Some(cur_meta.code.clone()),
            selected: is_auto,
            hit: SettingsHit::SetLocale("auto".to_string()),
        }];
        let mut loc_disp = if is_auto {
            format!("{auto_lbl} ({})", cur_meta.name)
        } else {
            format!("{} ({})", cur_meta.name, cur_meta.code)
        };
        for loc in vexel_i18n::available_locales() {
            let active = configured_loc.eq_ignore_ascii_case(&loc.code);
            if active {
                loc_disp = format!("{} ({})", loc.name, loc.code);
            }
            loc_items.push(DropdownItem {
                label: loc.name.clone(),
                sub: Some(loc.code.clone()),
                selected: active,
                hit: SettingsHit::SetLocale(loc.code.clone()),
            });
        }
        let dd_w = 220.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;
        let dd_y = cy + (row_h - dd_h) * 0.5;
        let dd_hit = SettingsHit::ToggleDropdown(DropdownId::Locale);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            dd_y,
            dd_w,
            dd_h,
            DropdownId::Locale,
            &loc_disp,
            st.open_dropdown == Some(DropdownId::Locale),
            st.hovered == Some(&dd_hit),
            true,
            loc_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            ui_font,
        );
        let preview_txt = vexel_i18n::tf(
            "settings.system.language_preview",
            &[
                ("date", &vexel_i18n::format_date(2026, 12, 12)),
                ("time", &vexel_i18n::format_time(14, 30)),
                ("number", &vexel_i18n::format_decimal(12.5, 1)),
            ],
        );
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (dd_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&lang_hdr),
            Some(&preview_txt),
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Row 2: Idle Auto-Lock Dropdown (replaces 6 pills!)
        let row_h = 50.0 * s;
        let cur_idle = st.config.idle_lock_secs.unwrap_or(0);
        let idle_presets: [u64; 6] = [0, 120, 300, 600, 900, 1800];
        let fmt_idle = |secs: u64| {
            if secs == 0 {
                vexel_i18n::t("settings.system.idle_off")
            } else {
                vexel_i18n::tf(
                    "settings.system.idle_min_fmt",
                    &[("mins", &(secs / 60).to_string())],
                )
            }
        };
        let idle_items: Vec<DropdownItem> = idle_presets
            .iter()
            .map(|&secs| DropdownItem {
                label: fmt_idle(secs),
                sub: None,
                selected: cur_idle == secs,
                hit: SettingsHit::SetIdleLock(secs),
            })
            .collect();
        let dd_y = cy + (row_h - dd_h) * 0.5;
        let idle_dd_hit = SettingsHit::ToggleDropdown(DropdownId::IdleLock);
        self.draw_select_field(
            canvas,
            text,
            s,
            dd_x,
            dd_y,
            dd_w,
            dd_h,
            DropdownId::IdleLock,
            &fmt_idle(cur_idle),
            st.open_dropdown == Some(DropdownId::IdleLock),
            st.hovered == Some(&idle_dd_hit),
            false,
            idle_items,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_text,
            c_muted,
            ui_font,
        );
        let idle_hdr = if cur_idle == 0 {
            vexel_i18n::t("settings.system.idle_lock_off")
        } else {
            vexel_i18n::tf(
                "settings.system.idle_lock_min",
                &[("mins", &(cur_idle / 60).to_string())],
            )
        };
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            (dd_x - x - 16.0 * s).max(100.0 * s),
            row_h,
            clean_label(&idle_hdr),
            None,
            ui_font,
            c_text,
            c_muted,
        );
        cy += row_h;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

        // Section: Update Notifications
        cy += 18.0 * s;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.system.updates_hdr"),
            ui_font,
            c_accent,
            c_border,
        );
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.system.updates_enabled"),
            Some(&vexel_i18n::t("settings.system.updates_enabled_desc")),
            st.config.updates.enabled,
            SettingsHit::ToggleUpdatesEnabled,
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
        if st.config.updates.enabled {
            let row_h = 50.0 * s;
            let cur_hours = st.config.updates.interval_hours;
            let interval_presets: [u32; 4] = [6, 12, 24, 168];
            let fmt_interval = |hrs: u32| match hrs {
                6 => vexel_i18n::t("settings.system.updates_every_6h"),
                12 => vexel_i18n::t("settings.system.updates_every_12h"),
                24 => vexel_i18n::t("settings.system.updates_daily"),
                168 => vexel_i18n::t("settings.system.updates_weekly"),
                other => vexel_i18n::tf(
                    "settings.system.updates_every_nh",
                    &[("hours", &other.to_string())],
                ),
            };
            let interval_items: Vec<DropdownItem> = interval_presets
                .iter()
                .map(|&hrs| DropdownItem {
                    label: fmt_interval(hrs),
                    sub: None,
                    selected: cur_hours == hrs,
                    hit: SettingsHit::SetUpdateInterval(hrs),
                })
                .collect();
            let dd_y = cy + (row_h - dd_h) * 0.5;
            let upd_dd_hit = SettingsHit::ToggleDropdown(DropdownId::UpdateInterval);
            self.draw_select_field(
                canvas,
                text,
                s,
                dd_x,
                dd_y,
                dd_w,
                dd_h,
                DropdownId::UpdateInterval,
                &fmt_interval(cur_hours),
                st.open_dropdown == Some(DropdownId::UpdateInterval),
                st.hovered == Some(&upd_dd_hit),
                false,
                interval_items,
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
                &vexel_i18n::t("settings.system.updates_interval"),
                None,
                ui_font,
                c_text,
                c_muted,
            );
            cy += row_h;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

            cy = self.draw_switch_row(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                &vexel_i18n::t("settings.system.updates_check_system"),
                None,
                st.config.updates.check_system,
                SettingsHit::ToggleUpdatesSystem,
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
            cy = self.draw_switch_row(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                &vexel_i18n::t("settings.system.updates_check_profile"),
                None,
                st.config.updates.check_profile,
                SettingsHit::ToggleUpdatesProfile,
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
        }
        cy += 8.0 * s;
        let chk_hit = SettingsHit::RunUpdateCheckNow;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x,
            cy,
            190.0 * s,
            30.0 * s,
            &vexel_i18n::t("settings.system.updates_check_now"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&chk_hit),
            chk_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_accent,
            c_err,
            ui_font,
        );
        cy += 34.0 * s;

        // Section: Host / System Info (clean hairline rows)
        cy += 18.0 * s;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.system.row_desktop"),
            ui_font,
            c_accent,
            c_border,
        );
        let rows: Vec<(String, String)> = vec![
            (
                vexel_i18n::t("settings.system.row_desktop"),
                "VEXEL DE 0.1.0 (Rust + Smithay 0.7 Wayland)".into(),
            ),
            (
                vexel_i18n::t("settings.system.row_os"),
                st.host.os_name.clone(),
            ),
            (
                vexel_i18n::t("settings.system.row_hostname"),
                st.host.hostname.clone(),
            ),
            (
                vexel_i18n::t("settings.system.row_kernel"),
                st.host.kernel.clone(),
            ),
            (
                vexel_i18n::t("settings.system.row_cpu"),
                vexel_i18n::tf(
                    "settings.system.cpu_cores",
                    &[
                        ("model", &st.host.cpu_model),
                        ("cores", &st.host.cpu_cores.to_string()),
                    ],
                ),
            ),
            (
                vexel_i18n::t("settings.system.row_ram"),
                format!(
                    "{} GiB RAM",
                    vexel_i18n::format_decimal(st.host.ram_total_gib, 1)
                ),
            ),
            (
                vexel_i18n::t("settings.system.row_display"),
                st.host.wayland_display.clone(),
            ),
            (
                vexel_i18n::t("settings.system.row_config"),
                st.config_path.display().to_string(),
            ),
        ];
        let info_rh = 30.0 * s;
        for (i, (k, v)) in rows.iter().enumerate() {
            text.draw_text(
                canvas,
                k,
                x as i32,
                cy as i32,
                (156.0 * s) as i32,
                info_rh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    bold: true,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            text.draw_text_ellipsized(
                canvas,
                v,
                (x + 162.0 * s) as i32,
                cy as i32,
                (w - 162.0 * s) as i32,
                info_rh as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.2 * s,
                    color: if i == 0 { c_ok } else { c_text },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += info_rh;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        }

        // Actions Row
        // Section: VEXEL OS Declarative System (/etc/nixos/vexel-managed.nix)
        cy += 18.0 * s;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.system.managed_hdr"),
            ui_font,
            c_accent,
            c_border,
        );
        if !st.managed_nix_available {
            self.draw_row_info(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                40.0 * s,
                &vexel_i18n::t("settings.system.managed_unavailable"),
                None,
                ui_font,
                c_muted,
                c_muted,
            );
            cy += 42.0 * s;
        } else {
            let m = st.managed_nix;
            use crate::managed_state::{effective, ManagedSwitch};
            let theme_synced = m.theme.as_deref() == Some(st.config.theme.as_str());
            let toggles: [(&str, &str, bool, SettingsHit); 10] = [
                (
                    "settings.system.managed_theme",
                    "settings.system.managed_theme_desc",
                    theme_synced,
                    SettingsHit::ToggleManagedThemeSync,
                ),
                (
                    "settings.system.managed_dev",
                    "settings.system.managed_dev_desc",
                    effective(m.profile_dev, ManagedSwitch::Dev),
                    SettingsHit::ToggleManagedDev,
                ),
                (
                    "settings.system.managed_gaming",
                    "settings.system.managed_gaming_desc",
                    effective(m.profile_gaming, ManagedSwitch::Gaming),
                    SettingsHit::ToggleManagedGaming,
                ),
                (
                    "settings.system.managed_flatpak",
                    "settings.system.managed_flatpak_desc",
                    effective(m.flatpak, ManagedSwitch::Flatpak),
                    SettingsHit::ToggleManagedFlatpak,
                ),
                (
                    "settings.system.managed_snapshots",
                    "settings.system.managed_snapshots_desc",
                    effective(m.snapshots, ManagedSwitch::Snapshots),
                    SettingsHit::ToggleManagedSnapshots,
                ),
                (
                    "settings.system.managed_tpm2",
                    "settings.system.managed_tpm2_desc",
                    effective(m.tpm2, ManagedSwitch::Tpm2),
                    SettingsHit::ToggleManagedTpm2,
                ),
                (
                    "settings.system.managed_hibernation",
                    "settings.system.managed_hibernation_desc",
                    effective(m.hibernation, ManagedSwitch::Hibernation),
                    SettingsHit::ToggleManagedHibernation,
                ),
                (
                    "settings.system.managed_fingerprint",
                    "settings.system.managed_fingerprint_desc",
                    effective(m.fingerprint, ManagedSwitch::Fingerprint),
                    SettingsHit::ToggleManagedFingerprint,
                ),
                (
                    "settings.system.managed_ocr",
                    "settings.system.managed_ocr_desc",
                    effective(m.ocr, ManagedSwitch::Ocr),
                    SettingsHit::ToggleManagedOcr,
                ),
                (
                    "settings.system.managed_rec",
                    "settings.system.managed_rec_desc",
                    effective(m.screen_recording, ManagedSwitch::ScreenRec),
                    SettingsHit::ToggleManagedScreenRec,
                ),
            ];
            // VEXEL OS only ships sbctl tooling (no signed boot chain yet), so the Secure Boot
            // row is shown only to users whose vexel-managed.nix already sets it.
            let secure_boot_row = m.secure_boot.map(|v| {
                (
                    "settings.system.managed_secureboot",
                    "settings.system.managed_secureboot_desc",
                    v,
                    SettingsHit::ToggleManagedSecureBoot,
                )
            });
            for (title_k, desc_k, val, hit) in toggles.into_iter().chain(secure_boot_row) {
                cy = self.draw_switch_row(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    w,
                    &vexel_i18n::t(title_k),
                    Some(&vexel_i18n::t(desc_k)),
                    val,
                    hit,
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
            }

            // Kernel series (boot.kernelPackages)
            cy += 10.0 * s;
            let row_h = 54.0 * s;
            let kernel_label =
                |id: &str| vexel_i18n::t(&format!("settings.system.managed_kernel_{id}"));
            let mut kernel_items = vec![DropdownItem {
                label: vexel_i18n::t("settings.system.managed_kernel_default"),
                sub: None,
                selected: m.kernel.is_none(),
                hit: SettingsHit::SetManagedKernel(None),
            }];
            for (id, _) in vexel_protocol::MANAGED_KERNELS {
                kernel_items.push(DropdownItem {
                    label: kernel_label(id),
                    sub: None,
                    selected: m.kernel.as_deref() == Some(*id),
                    hit: SettingsHit::SetManagedKernel(Some(id.to_string())),
                });
            }
            let kernel_disp = m
                .kernel
                .as_deref()
                .map(kernel_label)
                .unwrap_or_else(|| vexel_i18n::t("settings.system.managed_kernel_default"));
            let dd_w = 260.0 * s;
            let dd_h = 28.0 * s;
            let dd_x = x + w - dd_w;
            let dd_y = cy + (row_h - dd_h) * 0.5;
            let dd_hit = SettingsHit::ToggleDropdown(DropdownId::Kernel);
            self.draw_select_field(
                canvas,
                text,
                s,
                dd_x,
                dd_y,
                dd_w,
                dd_h,
                DropdownId::Kernel,
                &kernel_disp,
                st.open_dropdown == Some(DropdownId::Kernel),
                st.hovered == Some(&dd_hit),
                false,
                kernel_items,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_text,
                c_muted,
                ui_font,
            );
            let kernel_desc = vexel_i18n::tf(
                "settings.system.managed_kernel_desc",
                &[("running", &st.host.kernel)],
            );
            self.draw_row_info(
                canvas,
                text,
                s,
                x,
                cy,
                (dd_x - x - 16.0 * s).max(100.0 * s),
                row_h,
                &vexel_i18n::t("settings.system.managed_kernel"),
                Some(&kernel_desc),
                ui_font,
                c_text,
                c_muted,
            );
            cy += row_h;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);

            // System services: the file's setting, else what the running system has.
            cy += 18.0 * s;
            cy = self.draw_section_header(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                &vexel_i18n::t("settings.system.managed_services_hdr"),
                ui_font,
                c_accent,
                c_border,
            );
            for svc in vexel_protocol::MANAGED_SERVICES {
                let on = m
                    .services
                    .get(svc.id)
                    .copied()
                    .unwrap_or_else(|| vexel_protocol::managed_service_active_in_system(svc));
                cy = self.draw_switch_row(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    w,
                    &vexel_i18n::t(&format!("settings.system.managed_svc_{}", svc.id)),
                    Some(&vexel_i18n::t(&format!(
                        "settings.system.managed_svc_{}_desc",
                        svc.id
                    ))),
                    on,
                    SettingsHit::ToggleManagedService(svc.id),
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
            }

            cy += 10.0 * s;
            let mbh = 30.0 * s;
            let apply_hit = SettingsHit::ApplyManagedNix;
            let apply_lbl = if st.managed_nix_busy {
                vexel_i18n::t("settings.system.managed_applying")
            } else {
                vexel_i18n::t("settings.system.managed_apply")
            };
            self.draw_action_btn(
                canvas,
                text,
                s,
                x,
                cy,
                250.0 * s,
                mbh,
                &apply_lbl,
                if st.managed_nix_dirty && !st.managed_nix_busy {
                    ActionBtnStyle::Primary
                } else {
                    ActionBtnStyle::Secondary
                },
                st.hovered == Some(&apply_hit),
                apply_hit,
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
            let tpm_hit = SettingsHit::EnrollTpm2;
            self.draw_action_btn(
                canvas,
                text,
                s,
                x + 260.0 * s,
                cy,
                190.0 * s,
                mbh,
                &vexel_i18n::t("settings.system.managed_tpm_enroll"),
                ActionBtnStyle::Secondary,
                st.hovered == Some(&tpm_hit),
                tpm_hit,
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
            cy += mbh + 6.0 * s;

            if let Some(failure) = st.managed_nix_failure {
                cy = self.draw_rebuild_failure(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    w,
                    failure,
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
        }

        cy += 16.0 * s;
        let bh = 30.0 * s;
        let mut bx = x;

        let rel_hit = SettingsHit::ReloadWm;
        self.draw_action_btn(
            canvas,
            text,
            s,
            bx,
            cy,
            156.0 * s,
            bh,
            &vexel_i18n::t("settings.system.reload_wm"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&rel_hit),
            rel_hit,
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
        bx += 166.0 * s;

        let dir_hit = SettingsHit::OpenConfigDir;
        self.draw_action_btn(
            canvas,
            text,
            s,
            bx,
            cy,
            156.0 * s,
            bh,
            &vexel_i18n::t("settings.system.open_config_dir"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&dir_hit),
            dir_hit,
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
        bx += 166.0 * s;

        let rst_hit = SettingsHit::ResetDefaults;
        self.draw_action_btn(
            canvas,
            text,
            s,
            bx,
            cy,
            162.0 * s,
            bh,
            &vexel_i18n::t("settings.system.reset_defaults"),
            ActionBtnStyle::Danger,
            st.hovered == Some(&rst_hit),
            rst_hit,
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
        self.track_bottom(cy + bh + 12.0 * s);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_welcome(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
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
        let de = vexel_i18n::current_locale()
            .to_ascii_lowercase()
            .starts_with("de");

        let mut cy = self.draw_page_header(
            canvas,
            text,
            s,
            x,
            y,
            w,
            if de { "Willkommen bei VEXEL" } else { "Welcome to VEXEL" },
            if de {
                "Kurzübersicht für den schnellen Einstieg: Theme wählen, Shortcuts kennenlernen & loslegen."
            } else {
                "Quick start guide: pick your theme, learn the key power-user shortcuts, and dive in."
            },
            ui_font,
            c_text,
            c_text_sec,
        );
        cy += 8.0 * s;

        // 1. Quick Theme Picker Row
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            if de {
                "1. Erscheinungsbild wählen"
            } else {
                "1. Choose Your Theme"
            },
            ui_font,
            c_accent,
            c_border,
        );
        let gap = 8.0 * s;
        let count = st.themes.len().clamp(1, 4);
        let card_w = (w - gap * (count as f32 - 1.0)) / count as f32;
        let card_h = 46.0 * s;
        for (idx, tc) in st.themes.iter().take(4).enumerate() {
            let cx_i = x + idx as f32 * (card_w + gap);
            let active = tc.id == st.config.theme;
            let hit = SettingsHit::SelectTheme(idx);
            let hov = st.hovered == Some(&hit);
            let bg = if active {
                c_accent.with_alpha(30)
            } else if hov {
                c_surface.with_alpha(230)
            } else {
                c_surface
            };
            canvas.fill_rounded_rect(cx_i, cy, card_w, card_h, 8.0 * s, bg);
            canvas.stroke_rounded_rect(
                cx_i,
                cy,
                card_w,
                card_h,
                8.0 * s,
                if active { 1.5 * s } else { 1.0 },
                if active { c_accent } else { c_border },
            );
            let sw = Color::from_hex_or(&tc.theme.colors.accent, c_accent);
            canvas.fill_rounded_rect(
                cx_i + 10.0 * s,
                cy + 15.0 * s,
                14.0 * s,
                14.0 * s,
                7.0 * s,
                sw,
            );
            text.draw_text_ellipsized(
                canvas,
                tc.name,
                (cx_i + 30.0 * s) as i32,
                cy as i32,
                (card_w - 38.0 * s).max(20.0) as i32,
                card_h as i32,
                TextStyle {
                    font_family: ui_font,
                    monospace: false,
                    size: 12.0 * s,
                    bold: active,
                    color: c_text,
                    align: TextAlign::Left,
                },
            );
            self.push_hit(cx_i, cy, card_w, card_h, hit);
        }
        cy += card_h + 18.0 * s;

        // 2. Essential Shortcuts Cheat-Sheet
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            if de {
                "2. Die wichtigsten Tastenkürzel"
            } else {
                "2. Essential Keyboard Shortcuts"
            },
            ui_font,
            c_accent,
            c_border,
        );
        let shortcuts: [(&str, &str, &str); 7] = [
            (
                "Super",
                "Startmenü öffnen (Super antippen)",
                "Open Start Menu (tap Super)",
            ),
            (
                "Super + Space",
                "Quick Launcher (Apps, Rechner, @ Fenster, > Befehle)",
                "Quick Launcher (apps, calc, @ windows, > commands)",
            ),
            (
                "Super + ← / → / ↑",
                "Aero-Snap (50/50 Split, Quadranten, Maximieren)",
                "Aero-Snap (50/50 split, quadrants, maximize)",
            ),
            (
                "Super + V",
                "Zwischenablage-Verlauf (Text & Bilder)",
                "Clipboard History (text & images)",
            ),
            (
                "Super + Shift + S",
                "Screenshot, Anmerkungen, OCR (T) & Aufnahme (M)",
                "Screenshot, annotations, OCR (T) & record (M)",
            ),
            ("Alt + Tab", "Live-Fensterwechsel", "Live Window Switcher"),
            (
                "Super + Ctrl + ← / →",
                "Virtuellen Desktop wechseln",
                "Switch Virtual Desktops",
            ),
        ];
        let row_h = 34.0 * s;
        let key_style = TextStyle {
            font_family: mono_font,
            monospace: true,
            size: 11.2 * s,
            bold: true,
            color: c_accent,
            align: TextAlign::Left,
        };
        let key_col_w = shortcuts
            .iter()
            .map(|(combo, ..)| text.measure_width(combo, key_style))
            .fold(0.0, f32::max)
            .ceil()
            + 28.0 * s;
        for (combo, desc_de, desc_en) in shortcuts {
            canvas.fill_rounded_rect(
                x,
                cy,
                key_col_w - 10.0 * s,
                row_h - 6.0 * s,
                5.0 * s,
                c_surface,
            );
            canvas.stroke_rounded_rect(
                x,
                cy,
                key_col_w - 10.0 * s,
                row_h - 6.0 * s,
                5.0 * s,
                1.0,
                c_border,
            );
            text.draw_text_ellipsized(
                canvas,
                combo,
                (x + 8.0 * s) as i32,
                cy as i32,
                (key_col_w - 26.0 * s) as i32,
                (row_h - 6.0 * s) as i32,
                key_style,
            );
            text.draw_text_ellipsized(
                canvas,
                if de { desc_de } else { desc_en },
                (x + key_col_w) as i32,
                cy as i32,
                (w - key_col_w).max(60.0) as i32,
                (row_h - 6.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    monospace: false,
                    size: 12.0 * s,
                    bold: false,
                    color: c_text,
                    align: TextAlign::Left,
                },
            );
            cy += row_h;
        }

        // 3. Quick Actions & Done button
        cy += 14.0 * s;
        let bh = 32.0 * s;
        let mut bx = x;
        let btns: [(&str, SettingsHit, f32, ActionBtnStyle); 4] = [
            (
                if de {
                    "Loslegen ✓"
                } else {
                    "Get Started ✓"
                },
                SettingsHit::DismissWelcome,
                138.0 * s,
                ActionBtnStyle::Primary,
            ),
            (
                if de {
                    "Netzwerk & WLAN"
                } else {
                    "Network & Wi-Fi"
                },
                SettingsHit::Nav(crate::ui::SettingsPage::Network),
                142.0 * s,
                ActionBtnStyle::Secondary,
            ),
            (
                if de {
                    "Anzeigen & Nachtlicht"
                } else {
                    "Displays & Night Light"
                },
                SettingsHit::Nav(crate::ui::SettingsPage::Displays),
                164.0 * s,
                ActionBtnStyle::Secondary,
            ),
            (
                "VEXEL Store",
                SettingsHit::LaunchStore,
                118.0 * s,
                ActionBtnStyle::Secondary,
            ),
        ];
        for (lbl, hit, bw, style) in btns {
            if bx > x && bx + bw > x + w {
                bx = x;
                cy += bh + 8.0 * s;
            }
            let hov = st.hovered == Some(&hit);
            self.draw_action_btn(
                canvas,
                text,
                s,
                bx,
                cy,
                bw,
                bh,
                lbl,
                style,
                hov,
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
        self.track_bottom(cy + bh + 16.0 * s);
    }
}
