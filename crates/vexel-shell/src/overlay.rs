use std::time::{Duration, Instant};

use vexel_protocol::{Appearance, Theme, WindowInfo};
use vexel_ui::{
    Canvas, Color, IconLoader, ScrollbarMetrics, TextAlign, TextEngine, TextInput, TextStyle,
};

use crate::apps::{find_app_for_id, fuzzy_score, score_desktop_app, DesktopApp};
use crate::calc::evaluate_math;
use crate::emoji::search_emojis;
use crate::ipc_client;
use crate::taskbar::HitRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Launcher,
    Emoji,
    StartMenu,
}

#[derive(Debug, Clone)]
pub enum OverlayAction {
    Spawn(String),
    FocusWindow(u64),
    SetScale(f32),
    ShowDesktop,
    Reload,
    OpenLauncher,
    CalcResult(String),
    CopyEmoji(String),
    PowerAction(&'static str),
}

#[derive(Debug, Clone)]
pub struct OverlayItem {
    pub badge: String,
    pub icon_name: String,
    pub title: String,
    pub subtitle: String,
    pub tag: &'static str,
    pub is_calc: bool,
    pub action: OverlayAction,
}

pub struct OverlayState {
    pub kind: OverlayKind,
    pub input: TextInput,
    pub selected: usize,
    pub scroll_offset: usize,
    pub items: Vec<OverlayItem>,
    pub right_items: Vec<(String, String, OverlayAction)>,
    pub power_items: Vec<(String, &'static str, bool)>,
    pub confirm_power: Option<(&'static str, Instant)>,
    pub hit_items: Vec<(HitRect, usize)>,
    pub hit_right: Vec<(HitRect, usize)>,
    pub hit_power: Vec<(HitRect, usize)>,
    pub hovered_right: Option<usize>,
    pub hovered_power: Option<usize>,
    pub dragging_item: Option<usize>,
    pub render_scale: f32,
}

impl OverlayState {
    pub fn new(kind: OverlayKind, apps: &[DesktopApp], windows: &[WindowInfo]) -> Self {
        let right_items = vec![
            (
                vexel_i18n::t("shell.overlay.settings"),
                "Super+I".into(),
                OverlayAction::Spawn("vexel-settings".into()),
            ),
            (
                vexel_i18n::t("shell.overlay.quick_launcher"),
                "Sup+Sp".into(),
                OverlayAction::OpenLauncher,
            ),
            (
                vexel_i18n::t("shell.overlay.show_desktop"),
                "WM".into(),
                OverlayAction::ShowDesktop,
            ),
            (
                vexel_i18n::t("shell.overlay.reload_config"),
                "KDL".into(),
                OverlayAction::Reload,
            ),
            (
                vexel_i18n::t("shell.overlay.lock_screen"),
                "Super+L".into(),
                OverlayAction::Spawn("vexel-lock".into()),
            ),
        ];

        let power_items = vec![
            (vexel_i18n::t("shell.overlay.power_lock"), "lock", false),
            (vexel_i18n::t("shell.overlay.power_logout"), "logout", false),
            (
                vexel_i18n::t("shell.overlay.power_suspend"),
                "suspend",
                false,
            ),
            (vexel_i18n::t("shell.overlay.power_reboot"), "reboot", false),
            (vexel_i18n::t("shell.overlay.power_off"), "poweroff", true),
        ];

        let mut st = Self {
            kind,
            input: TextInput::new(),
            selected: 0,
            scroll_offset: 0,
            items: Vec::new(),
            right_items,
            power_items,
            confirm_power: None,
            hit_items: Vec::new(),
            hit_right: Vec::new(),
            hit_power: Vec::new(),
            hovered_right: None,
            hovered_power: None,
            dragging_item: None,
            render_scale: 2.0,
        };
        st.rebuild_items(apps, windows);
        st
    }

    pub fn visible_rows(&self) -> usize {
        match self.kind {
            OverlayKind::Launcher | OverlayKind::Emoji => 7,
            OverlayKind::StartMenu => 8,
        }
    }

    pub fn ensure_selected_visible(&mut self) {
        let vis = self.visible_rows();
        if self.items.len() <= vis {
            self.scroll_offset = 0;
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + vis {
            self.scroll_offset = self.selected + 1 - vis;
        }
        let max_off = self.items.len().saturating_sub(vis);
        self.scroll_offset = self.scroll_offset.min(max_off);
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let vis = self.visible_rows();
        let max_off = self.items.len().saturating_sub(vis);
        if max_off == 0 {
            self.scroll_offset = 0;
            return;
        }
        self.scroll_offset =
            (self.scroll_offset as isize + delta).clamp(0, max_off as isize) as usize;
    }

    /// Two-click safety check for destructive power actions (`poweroff`, `reboot`, `logout`).
    /// Returns `true` if confirmed (or non-destructive), `false` if armed for confirmation.
    pub fn check_or_arm_power_confirm(&mut self, cmd: &'static str) -> bool {
        let destructive = matches!(cmd, "poweroff" | "reboot" | "logout");
        if !destructive {
            self.confirm_power = None;
            return true;
        }
        if let Some((armed, at)) = self.confirm_power {
            if armed == cmd && at.elapsed() <= Duration::from_secs(5) {
                self.confirm_power = None;
                return true;
            }
        }
        self.confirm_power = Some((cmd, Instant::now()));
        false
    }

    pub fn logical_size(&self) -> (u32, u32) {
        let (w, h) = match self.kind {
            OverlayKind::Launcher | OverlayKind::Emoji => (580, 390),
            OverlayKind::StartMenu => (468, 412),
        };
        (
            vexel_ui::scale_logical_u32(w),
            vexel_ui::scale_logical_u32(h),
        )
    }

    pub fn mode_label(&self) -> &'static str {
        if self.kind == OverlayKind::Emoji {
            return "EMOJI";
        }
        let q = self.input.text().trim();
        if q.starts_with(':') {
            "EMOJI"
        } else if q.starts_with('>') {
            "CMD"
        } else if q.starts_with('@') {
            "WIN"
        } else if q.starts_with('=') || evaluate_math(q).is_some() {
            "CALC"
        } else {
            "ALL"
        }
    }

    pub fn rebuild_items(&mut self, apps: &[DesktopApp], windows: &[WindowInfo]) {
        let q = self.input.text().trim();
        let mut results: Vec<(i32, OverlayItem)> = Vec::new();

        let cmd_item = |badge: &str,
                        title: &str,
                        subtitle: &str,
                        tag: &'static str,
                        action: OverlayAction,
                        aliases: String| {
            (
                OverlayItem {
                    badge: badge.into(),
                    icon_name: String::new(),
                    title: title.into(),
                    subtitle: subtitle.into(),
                    tag,
                    is_calc: false,
                    action,
                },
                aliases,
            )
        };

        let cmds = || -> Vec<(OverlayItem, String)> {
            vec![
                cmd_item(
                    "SC",
                    "> Scale: 100% (1.0)",
                    "vexel-ctl ui scale 1.0",
                    "CMD",
                    OverlayAction::SetScale(1.0),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "SC",
                    "> Scale: 125% (1.25)",
                    "vexel-ctl ui scale 1.25",
                    "CMD",
                    OverlayAction::SetScale(1.25),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "SC",
                    "> Scale: 140% (1.4)",
                    "vexel-ctl ui scale 1.4",
                    "CMD",
                    OverlayAction::SetScale(1.4),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "SC",
                    "> Scale: 160% (1.6)",
                    "vexel-ctl ui scale 1.6",
                    "CMD",
                    OverlayAction::SetScale(1.6),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "LK",
                    &vexel_i18n::t("shell.overlay.cmd_lock"),
                    &vexel_i18n::t("shell.overlay.cmd_lock_sub"),
                    "PWR",
                    OverlayAction::PowerAction("lock"),
                    format!(
                        "{} {} lock screen",
                        vexel_i18n::t_en("shell.overlay.cmd_lock"),
                        vexel_i18n::t_en("shell.overlay.cmd_lock_sub")
                    ),
                ),
                cmd_item(
                    "LO",
                    &vexel_i18n::t("shell.overlay.cmd_logout"),
                    &vexel_i18n::t("shell.overlay.cmd_logout_sub"),
                    "PWR",
                    OverlayAction::PowerAction("logout"),
                    format!(
                        "{} {} logout sign out",
                        vexel_i18n::t_en("shell.overlay.cmd_logout"),
                        vexel_i18n::t_en("shell.overlay.cmd_logout_sub")
                    ),
                ),
                cmd_item(
                    "ZZ",
                    &vexel_i18n::t("shell.overlay.cmd_suspend"),
                    &vexel_i18n::t("shell.overlay.cmd_suspend_sub"),
                    "PWR",
                    OverlayAction::PowerAction("suspend"),
                    format!(
                        "{} {} sleep standby",
                        vexel_i18n::t_en("shell.overlay.cmd_suspend"),
                        vexel_i18n::t_en("shell.overlay.cmd_suspend_sub")
                    ),
                ),
                cmd_item(
                    "RB",
                    &vexel_i18n::t("shell.overlay.cmd_reboot"),
                    &vexel_i18n::t("shell.overlay.cmd_reboot_sub"),
                    "PWR",
                    OverlayAction::PowerAction("reboot"),
                    format!(
                        "{} {} restart reboot",
                        vexel_i18n::t_en("shell.overlay.cmd_reboot"),
                        vexel_i18n::t_en("shell.overlay.cmd_reboot_sub")
                    ),
                ),
                cmd_item(
                    "PW",
                    &vexel_i18n::t("shell.overlay.cmd_poweroff"),
                    &vexel_i18n::t("shell.overlay.cmd_poweroff_sub"),
                    "PWR",
                    OverlayAction::PowerAction("poweroff"),
                    format!(
                        "{} {} shutdown poweroff turn off",
                        vexel_i18n::t_en("shell.overlay.cmd_poweroff"),
                        vexel_i18n::t_en("shell.overlay.cmd_poweroff_sub")
                    ),
                ),
                cmd_item(
                    "WM",
                    &vexel_i18n::t("shell.overlay.cmd_show_desktop"),
                    &vexel_i18n::t("shell.overlay.cmd_show_desktop_sub"),
                    "CMD",
                    OverlayAction::ShowDesktop,
                    format!(
                        "{} {}",
                        vexel_i18n::t_en("shell.overlay.cmd_show_desktop"),
                        vexel_i18n::t_en("shell.overlay.cmd_show_desktop_sub")
                    ),
                ),
                cmd_item(
                    "RL",
                    &vexel_i18n::t("shell.overlay.cmd_reload"),
                    &vexel_i18n::t("shell.overlay.cmd_reload_sub"),
                    "CMD",
                    OverlayAction::Reload,
                    format!(
                        "{} {}",
                        vexel_i18n::t_en("shell.overlay.cmd_reload"),
                        vexel_i18n::t_en("shell.overlay.cmd_reload_sub")
                    ),
                ),
            ]
        };

        if self.kind == OverlayKind::StartMenu {
            for app in apps {
                if let Some(score) = score_desktop_app(q, app) {
                    results.push((
                        score,
                        OverlayItem {
                            badge: app.badge.clone(),
                            icon_name: app.icon.clone(),
                            title: app.name.clone(),
                            subtitle: app.comment.clone(),
                            tag: "APP",
                            is_calc: false,
                            action: OverlayAction::Spawn(app.exec.clone()),
                        },
                    ));
                }
            }
            if !q.is_empty() {
                results.sort_by_key(|a| std::cmp::Reverse(a.0));
            }
            self.items = results.into_iter().map(|(_, i)| i).collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.scroll_offset = 0;
            self.ensure_selected_visible();
            return;
        }

        if self.kind == OverlayKind::Emoji {
            let sub = q.strip_prefix(':').unwrap_or(q).trim();
            let copy_hint = vexel_i18n::t("shell.overlay.emoji_subtitle");
            self.items = search_emojis(sub)
                .into_iter()
                .map(|e| OverlayItem {
                    badge: e.glyph.to_string(),
                    icon_name: String::new(),
                    title: e.name.to_string(),
                    subtitle: format!("{} · {copy_hint}", e.keywords),
                    tag: "EMOJI",
                    is_calc: false,
                    action: OverlayAction::CopyEmoji(e.glyph.to_string()),
                })
                .collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.scroll_offset = 0;
            self.ensure_selected_visible();
            return;
        }

        // Launcher mode:
        if let Some(sub) = q.strip_prefix(':') {
            let copy_hint = vexel_i18n::t("shell.overlay.emoji_subtitle");
            self.items = search_emojis(sub.trim())
                .into_iter()
                .map(|e| OverlayItem {
                    badge: e.glyph.to_string(),
                    icon_name: String::new(),
                    title: e.name.to_string(),
                    subtitle: format!("{} · {copy_hint}", e.keywords),
                    tag: "EMOJI",
                    is_calc: false,
                    action: OverlayAction::CopyEmoji(e.glyph.to_string()),
                })
                .collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.scroll_offset = 0;
            self.ensure_selected_visible();
            return;
        }

        if let Some((expr, formatted)) = evaluate_math(q) {
            results.push((
                2000,
                OverlayItem {
                    badge: "=".into(),
                    icon_name: String::new(),
                    title: format!("{expr} = {formatted}"),
                    subtitle: vexel_i18n::t("shell.overlay.calc_subtitle"),
                    tag: "CALC",
                    is_calc: true,
                    action: OverlayAction::CalcResult(formatted),
                },
            ));
        }

        if let Some(sub) = q.strip_prefix('>') {
            let sub = sub.trim();
            for (cmd, aliases) in cmds() {
                let hay = format!("{} {} {}", cmd.title, cmd.subtitle, aliases);
                if let Some(score) = fuzzy_score(sub, &hay) {
                    results.push((score, cmd));
                }
            }
        } else if let Some(sub) = q.strip_prefix('@') {
            let sub = sub.trim();
            for w in windows {
                let title = if !w.title.is_empty() {
                    w.title.clone()
                } else {
                    w.app_id.clone()
                };
                let hay = format!("{} {}", title, w.app_id);
                if let Some(score) = fuzzy_score(sub, &hay) {
                    let icon_name = find_app_for_id(apps, &w.app_id)
                        .map(|a| a.icon.clone())
                        .unwrap_or_else(|| w.app_id.clone());
                    results.push((
                        score,
                        OverlayItem {
                            badge: "@".into(),
                            icon_name,
                            title: format!("@ {title}"),
                            subtitle: if w.minimized {
                                vexel_i18n::t("shell.overlay.win_minimized")
                            } else {
                                vexel_i18n::t("shell.overlay.win_focus")
                            },
                            tag: "WIN",
                            is_calc: false,
                            action: OverlayAction::FocusWindow(w.id),
                        },
                    ));
                }
            }
        } else if !q.starts_with('=') {
            for app in apps {
                if let Some(score) = score_desktop_app(q, app) {
                    results.push((
                        score + 50,
                        OverlayItem {
                            badge: app.badge.clone(),
                            icon_name: app.icon.clone(),
                            title: app.name.clone(),
                            subtitle: app.comment.clone(),
                            tag: "APP",
                            is_calc: false,
                            action: OverlayAction::Spawn(app.exec.clone()),
                        },
                    ));
                }
            }
            if !q.is_empty() {
                for w in windows {
                    let title = if !w.title.is_empty() {
                        w.title.clone()
                    } else {
                        w.app_id.clone()
                    };
                    if let Some(score) = fuzzy_score(q, &format!("{title} {}", w.app_id)) {
                        let icon_name = find_app_for_id(apps, &w.app_id)
                            .map(|a| a.icon.clone())
                            .unwrap_or_else(|| w.app_id.clone());
                        results.push((
                            score + 30,
                            OverlayItem {
                                badge: "@".into(),
                                icon_name,
                                title: format!("@ {title}"),
                                subtitle: vexel_i18n::t("shell.overlay.win_focus"),
                                tag: "WIN",
                                is_calc: false,
                                action: OverlayAction::FocusWindow(w.id),
                            },
                        ));
                    }
                }
                for (cmd, aliases) in cmds() {
                    if let Some(score) =
                        fuzzy_score(q, &format!("{} {} {}", cmd.title, cmd.subtitle, aliases))
                    {
                        results.push((score, cmd));
                    }
                }
            }
        }

        if !q.is_empty() {
            results.sort_by_key(|a| std::cmp::Reverse(a.0));
        }
        self.items = results.into_iter().map(|(_, i)| i).collect();
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.scroll_offset = 0;
        self.ensure_selected_visible();
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        let len = self.items.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(len)) as usize;
        self.ensure_selected_visible();
    }

    pub fn hit_test_item(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_items {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    pub fn hit_test_right(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_right {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    pub fn hit_test_power(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_power {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        icons: &mut IconLoader,
        theme: &Theme,
        buf_scale: f32,
    ) {
        self.hit_items.clear();
        self.hit_right.clear();
        self.hit_power.clear();
        self.render_scale = buf_scale;

        let layout_s = vexel_ui::ui_layout_scale(buf_scale);
        match self.kind {
            OverlayKind::Launcher | OverlayKind::Emoji => {
                self.render_launcher(canvas, text, icons, theme, layout_s)
            }
            OverlayKind::StartMenu => self.render_start_menu(canvas, text, icons, theme, layout_s),
        }
    }

    fn render_launcher(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        icons: &mut IconLoader,
        theme: &Theme,
        s: f32,
    ) {
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let radius = (theme.geometry.popover_radius as f32 * s).max(6.0);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg_draw = if is_fluent { bg.with_alpha(228) } else { bg };
        let surf_draw = if is_fluent {
            surface.with_alpha(210)
        } else {
            surface
        };
        let pop_border = if is_fluent {
            Color::rgba(158, 184, 236, 70)
        } else {
            accent
        };

        let head_h = (52.0 * s).round() as i32;
        let foot_h = (30.0 * s).round() as i32;
        let foot_y = h - foot_h;
        let border_w = (1.5 * s).max(2.0);
        let (fill_inset, fill_r) = if pop_border.a == 255 {
            let ins = border_w * 0.5;
            (ins, (radius - ins).max(0.0))
        } else {
            (0.0, radius)
        };
        let fill_w = (w as f32 - fill_inset * 2.0).max(0.0);
        let div_x = border_w * 0.5;
        let div_w = (w as f32 - border_w).max(0.0);

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect_corners(
            fill_inset,
            fill_inset,
            fill_w,
            (head_h as f32 - fill_inset).max(0.0),
            fill_r,
            fill_r,
            0.0,
            0.0,
            surf_draw,
        );
        canvas.fill_rect(
            fill_inset,
            head_h as f32,
            fill_w,
            (foot_y - head_h).max(0) as f32,
            bg_draw,
        );
        canvas.fill_rounded_rect_corners(
            fill_inset,
            foot_y as f32,
            fill_w,
            (h as f32 - fill_inset - foot_y as f32).max(0.0),
            0.0,
            0.0,
            fill_r,
            fill_r,
            surf_draw,
        );
        canvas.fill_rect(div_x, head_h as f32, div_w, s.max(1.0), border);
        canvas.fill_rect(div_x, foot_y as f32, div_w, s.max(1.0), border);
        canvas.stroke_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, border_w, pop_border);

        // Top search bar content

        let pad = (14.0 * s).round() as i32;
        text.draw_text(
            canvas,
            ">",
            pad,
            0,
            (22.0 * s).round() as i32,
            head_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 18.0 * s,
                bold: true,
                color: accent,
                align: TextAlign::Left,
            },
        );

        let pill_w = (48.0 * s).round() as i32;
        let pill_h = (22.0 * s).round() as i32;
        let pill_x = w - pad - pill_w;
        let pill_y = (head_h - pill_h) / 2;
        canvas.fill_rounded_rect(
            pill_x as f32,
            pill_y as f32,
            pill_w as f32,
            pill_h as f32,
            pill_h as f32 * 0.5,
            accent.with_alpha(45),
        );
        canvas.stroke_rounded_rect(
            pill_x as f32,
            pill_y as f32,
            pill_w as f32,
            pill_h as f32,
            pill_h as f32 * 0.5,
            s.max(1.0),
            accent,
        );
        text.draw_text(
            canvas,
            self.mode_label(),
            pill_x,
            pill_y,
            pill_w,
            pill_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 10.0 * s,
                bold: true,
                color: accent,
                align: TextAlign::Center,
            },
        );

        let input_x = pad + (24.0 * s).round() as i32;
        let input_w = (pill_x - input_x - pad).max(40);
        let placeholder = if self.kind == OverlayKind::Emoji {
            vexel_i18n::t("shell.overlay.emoji_placeholder")
        } else {
            vexel_i18n::t("shell.overlay.launcher_placeholder")
        };
        let inp_h = (head_h - (10.0 * s).round() as i32).max((26.0 * s).round() as i32);
        let inp_y = (head_h - inp_h) / 2;
        self.input.render(
            canvas,
            text,
            input_x as f32,
            inp_y as f32,
            input_w as f32,
            inp_h as f32,
            s,
            theme,
            &placeholder,
            14.5 * s,
            None,
        );

        // Footer bar content
        let footer_txt = if self.kind == OverlayKind::Emoji {
            vexel_i18n::t("shell.overlay.emoji_footer")
        } else {
            vexel_i18n::t("shell.overlay.launcher_footer")
        };
        text.draw_text(
            canvas,
            &footer_txt,
            pad,
            foot_y,
            w - pad * 2,
            foot_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 10.0 * s,
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );

        // Results list
        let list_y = head_h + (8.0 * s).round() as i32;
        let list_h = (foot_y - list_y - (6.0 * s).round() as i32).max(40);
        let row_h = (42.0 * s).round() as i32;
        let row_gap = (3.0 * s).round() as i32;
        let row_pad = (8.0 * s).round() as i32;

        if self.items.is_empty() {
            let empty_txt = vexel_i18n::t("shell.overlay.no_matches");
            text.draw_text(
                canvas,
                &empty_txt,
                pad,
                list_y,
                w - pad * 2,
                list_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 12.5 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
            return;
        }

        let badge_s = (26.0 * s).round() as i32;
        let vis = self.visible_rows();
        let has_sb = self.items.len() > vis;
        let sb_pad = if has_sb { (10.0 * s).round() as i32 } else { 0 };
        for (vis_idx, (idx, item)) in self
            .items
            .iter()
            .enumerate()
            .skip(self.scroll_offset)
            .take(vis)
            .enumerate()
        {
            let ry = list_y + (vis_idx as i32) * (row_h + row_gap);
            if ry + row_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: row_pad,
                y: ry,
                w: w - row_pad * 2 - sb_pad,
                h: row_h,
            };
            let is_sel = idx == self.selected;

            if is_sel {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    5.0 * s,
                    accent.with_alpha(46),
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    5.0 * s,
                    s.max(1.0),
                    accent,
                );
            }

            // Real app icon if available, else styled 2-letter badge
            let bx = rect.x + (8.0 * s).round() as i32;
            let by = rect.y + (rect.h - badge_s) / 2;
            let is_dark = theme.meta.appearance == Appearance::Dark;
            let resolved_icon = if !item.icon_name.is_empty() {
                icons.load_ref(&item.icon_name, None, is_dark, false, 48, text_pri)
            } else {
                None
            };
            if let Some(pix) = resolved_icon {
                let icon_s = ((20.0 * s).round() as i32).clamp(14, badge_s);
                let scale = (icon_s as f32 / pix.width.max(1) as f32)
                    .min(icon_s as f32 / pix.height.max(1) as f32);
                let dw = (pix.width as f32 * scale).round().max(1.0) as i32;
                let dh = (pix.height as f32 * scale).round().max(1.0) as i32;
                canvas.draw_rgba_scaled_smooth(
                    &pix.rgba,
                    pix.width,
                    pix.height,
                    bx + (badge_s - dw) / 2,
                    by + (badge_s - dh) / 2,
                    dw,
                    dh,
                );
            } else {
                let is_emoji = item.tag == "EMOJI";
                let badge_col = if item.is_calc { ok_col } else { accent };
                canvas.fill_rounded_rect(
                    bx as f32,
                    by as f32,
                    badge_s as f32,
                    badge_s as f32,
                    4.0 * s,
                    surface,
                );
                canvas.stroke_rounded_rect(
                    bx as f32,
                    by as f32,
                    badge_s as f32,
                    badge_s as f32,
                    4.0 * s,
                    s.max(1.0),
                    if item.is_calc { ok_col } else { border },
                );
                text.draw_text(
                    canvas,
                    &item.badge,
                    bx,
                    by,
                    badge_s,
                    badge_s,
                    TextStyle {
                        font_family: if is_emoji { None } else { Some(&mono_font) },
                        monospace: !is_emoji,
                        size: if is_emoji { 16.5 * s } else { 10.5 * s },
                        bold: !is_emoji,
                        color: if is_emoji { text_pri } else { badge_col },
                        align: TextAlign::Center,
                    },
                );
            }

            // Tag pill right
            let tag_w = (44.0 * s).round() as i32;
            let tag_h = (18.0 * s).round() as i32;
            let tag_x = rect.x + rect.w - (10.0 * s).round() as i32 - tag_w;
            let tag_y = rect.y + (rect.h - tag_h) / 2;
            canvas.fill_rounded_rect(
                tag_x as f32,
                tag_y as f32,
                tag_w as f32,
                tag_h as f32,
                3.0 * s,
                surface,
            );
            text.draw_text(
                canvas,
                item.tag,
                tag_x,
                tag_y,
                tag_w,
                tag_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: 9.5 * s,
                    bold: true,
                    color: text_sec,
                    align: TextAlign::Center,
                },
            );

            // Title & subtitle
            let tx = bx + badge_s + (10.0 * s).round() as i32;
            let tw = (tag_x - tx - (10.0 * s).round() as i32).max(20);
            let top_h = (rect.h as f32 * 0.56).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                &item.title,
                tx,
                rect.y + (2.0 * s).round() as i32,
                tw,
                top_h,
                TextStyle {
                    font_family: Some(if item.is_calc { &mono_font } else { &ui_font }),
                    monospace: item.is_calc,
                    size: 13.0 * s,
                    bold: true,
                    color: if item.is_calc { ok_col } else { text_pri },
                    align: TextAlign::Left,
                },
            );
            text.draw_text_ellipsized(
                canvas,
                &item.subtitle,
                tx,
                rect.y + top_h - (2.0 * s).round() as i32,
                tw,
                rect.h - top_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.5 * s,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );

            self.hit_items.push((rect, idx));
        }

        if let Some(sb) = ScrollbarMetrics::compute(
            (w - (8.0 * s).round() as i32) as f32,
            list_y as f32,
            (4.0 * s).max(3.0),
            list_h as f32,
            self.items.len(),
            vis,
            self.scroll_offset,
            24.0 * s,
        ) {
            sb.render(canvas, false, false, theme);
        }
    }

    fn render_start_menu(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        icons: &mut IconLoader,
        theme: &Theme,
        s: f32,
    ) {
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let hover_col = if theme.meta.appearance == Appearance::Light {
            Color::rgba(15, 23, 42, 18)
        } else {
            Color::rgba(255, 255, 255, 20)
        };

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let radius = (theme.geometry.popover_radius as f32 * s).max(6.0);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg_draw = if is_fluent { bg.with_alpha(228) } else { bg };
        let surf_draw = if is_fluent {
            surface.with_alpha(206)
        } else {
            surface
        };
        let pop_border = if is_fluent {
            Color::rgba(158, 184, 236, 62)
        } else {
            border
        };

        let head_h = (40.0 * s).round() as i32;
        let foot_h = (36.0 * s).round() as i32;
        let foot_y = h - foot_h;
        let pad = (10.0 * s).round() as i32;
        let border_w = s.max(1.0);
        let (fill_inset, fill_r) = if pop_border.a == 255 {
            let ins = border_w * 0.5;
            (ins, (radius - ins).max(0.0))
        } else {
            (0.0, radius)
        };
        let fill_w = (w as f32 - fill_inset * 2.0).max(0.0);
        let div_x = border_w * 0.5;
        let div_w = (w as f32 - border_w).max(0.0);

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect_corners(
            fill_inset,
            fill_inset,
            fill_w,
            (head_h as f32 - fill_inset).max(0.0),
            fill_r,
            fill_r,
            0.0,
            0.0,
            surf_draw,
        );
        canvas.fill_rect(
            fill_inset,
            head_h as f32,
            fill_w,
            (foot_y - head_h).max(0) as f32,
            bg_draw,
        );
        canvas.fill_rounded_rect_corners(
            fill_inset,
            foot_y as f32,
            fill_w,
            (h as f32 - fill_inset - foot_y as f32).max(0.0),
            0.0,
            0.0,
            fill_r,
            fill_r,
            surf_draw,
        );
        canvas.fill_rect(div_x, head_h as f32, div_w, s.max(1.0), border);
        canvas.fill_rect(div_x, foot_y as f32, div_w, s.max(1.0), border);
        canvas.stroke_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, border_w, pop_border);

        // Search header content

        text.draw_text(
            canvas,
            ">",
            pad,
            0,
            (18.0 * s).round() as i32,
            head_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 14.0 * s,
                bold: true,
                color: accent,
                align: TextAlign::Left,
            },
        );
        let start_ph = vexel_i18n::t("shell.overlay.start_placeholder");
        let inp_x = pad + (18.0 * s).round() as i32;
        let inp_w = (w - pad * 2 - (22.0 * s).round() as i32).max(60);
        let inp_h = (head_h - (10.0 * s).round() as i32).max((24.0 * s).round() as i32);
        let inp_y = (head_h - inp_h) / 2;
        self.input.render(
            canvas,
            text,
            inp_x as f32,
            inp_y as f32,
            inp_w as f32,
            inp_h as f32,
            s,
            theme,
            &start_ph,
            12.0 * s,
            None,
        );

        // Footer with clickable Power Bar (Lock / Logout / Suspend / Reboot / Poweroff)
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let p_gap = (5.0 * s).round() as i32;
        let p_count = self.power_items.len() as i32;
        let p_avail = w - pad * 2 - p_gap * (p_count - 1);
        let p_w = (p_avail / p_count.max(1)).max(40);
        let p_h = (foot_h - (10.0 * s).round() as i32).max(18);
        let p_y = foot_y + (foot_h - p_h) / 2;
        for (p_idx, (label, cmd, danger)) in self.power_items.iter().enumerate() {
            let danger = *danger;
            let armed = self
                .confirm_power
                .map(|(c, at)| c == *cmd && at.elapsed() <= Duration::from_secs(5))
                .unwrap_or(false);
            let rect = HitRect {
                x: pad + (p_idx as i32) * (p_w + p_gap),
                y: p_y,
                w: p_w,
                h: p_h,
            };
            let is_hov = self.hovered_power == Some(p_idx);
            let fill = if armed {
                err_col.with_alpha(210)
            } else if is_hov {
                if danger {
                    err_col.with_alpha(52)
                } else {
                    hover_col
                }
            } else {
                bg
            };
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                4.0 * s,
                fill,
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                4.0 * s,
                1.0,
                if armed || (is_hov && danger) {
                    err_col
                } else {
                    border
                },
            );
            let confirm_lbl = format!("{}?", label);
            let shown_lbl = if armed {
                confirm_lbl.as_str()
            } else {
                label.as_str()
            };
            text.draw_text(
                canvas,
                shown_lbl,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.2 * s,
                    bold: is_hov || armed,
                    color: if armed {
                        Color::WHITE
                    } else if danger {
                        err_col
                    } else if is_hov {
                        text_pri
                    } else {
                        text_sec
                    },
                    align: TextAlign::Center,
                },
            );
            self.hit_power.push((rect, p_idx));
        }

        // Two-column body
        let body_y = head_h + 1;
        let body_h = foot_y - body_y;
        let split_x = (w as f32 * 0.56).round() as i32;
        canvas.fill_rect(
            split_x as f32,
            body_y as f32,
            s.max(1.0),
            body_h as f32,
            border,
        );

        let sec_h = (22.0 * s).round() as i32;
        let sec_apps = vexel_i18n::t("shell.overlay.section_apps");
        text.draw_text(
            canvas,
            &sec_apps,
            pad,
            body_y + (4.0 * s) as i32,
            split_x - pad * 2,
            sec_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: 9.5 * s,
                bold: true,
                color: text_mut,
                align: TextAlign::Left,
            },
        );
        let sec_sys = vexel_i18n::t("shell.overlay.section_system");
        text.draw_text(
            canvas,
            &sec_sys,
            split_x + pad,
            body_y + (4.0 * s) as i32,
            w - split_x - pad * 2,
            sec_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: 9.5 * s,
                bold: true,
                color: text_mut,
                align: TextAlign::Left,
            },
        );

        // Left column: Apps (scrollable + empty state!)
        let row_h = (36.0 * s).round() as i32;
        let badge_s = (22.0 * s).round() as i32;
        let start_y = body_y + sec_h + (4.0 * s) as i32;
        if self.items.is_empty() {
            let empty_txt = vexel_i18n::t("shell.overlay.no_matches");
            text.draw_text(
                canvas,
                &empty_txt,
                pad,
                start_y,
                split_x - pad * 2,
                (foot_y - start_y).max(40),
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.5 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
        }
        let vis = self.visible_rows();
        let has_sb = self.items.len() > vis;
        let sb_pad = if has_sb { (8.0 * s).round() as i32 } else { 0 };
        for (vis_idx, (idx, item)) in self
            .items
            .iter()
            .enumerate()
            .skip(self.scroll_offset)
            .take(vis)
            .enumerate()
        {
            let ry = start_y + (vis_idx as i32) * (row_h + (2.0 * s) as i32);
            if ry + row_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: (6.0 * s) as i32,
                y: ry,
                w: split_x - (12.0 * s) as i32 - sb_pad,
                h: row_h,
            };
            if self.dragging_item == Some(idx) {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    accent.with_alpha(64),
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    (1.5 * s).max(1.0),
                    accent,
                );
            } else if idx == self.selected {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    accent.with_alpha(44),
                );
            }
            let bx = rect.x + (6.0 * s) as i32;
            let by = rect.y + (rect.h - badge_s) / 2;
            let is_dark = theme.meta.appearance == Appearance::Dark;
            let resolved_icon = if !item.icon_name.is_empty() {
                icons.load_ref(&item.icon_name, None, is_dark, false, 48, text_pri)
            } else {
                None
            };
            if let Some(pix) = resolved_icon {
                let icon_s = ((18.0 * s).round() as i32).clamp(12, badge_s);
                let scale = (icon_s as f32 / pix.width.max(1) as f32)
                    .min(icon_s as f32 / pix.height.max(1) as f32);
                let dw = (pix.width as f32 * scale).round().max(1.0) as i32;
                let dh = (pix.height as f32 * scale).round().max(1.0) as i32;
                canvas.draw_rgba_scaled_smooth(
                    &pix.rgba,
                    pix.width,
                    pix.height,
                    bx + (badge_s - dw) / 2,
                    by + (badge_s - dh) / 2,
                    dw,
                    dh,
                );
            } else {
                canvas.fill_rounded_rect(
                    bx as f32,
                    by as f32,
                    badge_s as f32,
                    badge_s as f32,
                    3.0 * s,
                    surface,
                );
                text.draw_text(
                    canvas,
                    &item.badge,
                    bx,
                    by,
                    badge_s,
                    badge_s,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: 9.5 * s,
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
            }
            let tx = bx + badge_s + (7.0 * s) as i32;
            let tw = (rect.x + rect.w - tx - (6.0 * s) as i32).max(12);
            text.draw_text_ellipsized(
                canvas,
                &item.title,
                tx,
                rect.y,
                tw,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.8 * s,
                    bold: idx == self.selected,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            self.hit_items.push((rect, idx));
        }

        if let Some(sb) = ScrollbarMetrics::compute(
            (split_x - (7.0 * s).round() as i32) as f32,
            start_y as f32,
            (4.0 * s).max(3.0),
            (foot_y - start_y - (6.0 * s).round() as i32).max(24) as f32,
            self.items.len(),
            vis,
            self.scroll_offset,
            22.0 * s,
        ) {
            sb.render(canvas, false, false, theme);
        }

        // Right column: System links
        let link_h = (28.0 * s).round() as i32;
        for (idx, (label, tag, _)) in self.right_items.iter().enumerate() {
            let ry = start_y + (idx as i32) * (link_h + (2.0 * s) as i32);
            if ry + link_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: split_x + (6.0 * s) as i32,
                y: ry,
                w: w - split_x - (12.0 * s) as i32,
                h: link_h,
            };
            if self.hovered_right == Some(idx) {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    hover_col,
                );
            }
            let tag_w = (44.0 * s) as i32;
            text.draw_text(
                canvas,
                label,
                rect.x + (6.0 * s) as i32,
                rect.y,
                rect.w - tag_w - (10.0 * s) as i32,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.2 * s,
                    bold: false,
                    color: if self.hovered_right == Some(idx) {
                        text_pri
                    } else {
                        text_sec
                    },
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                tag,
                rect.x + rect.w - tag_w - (4.0 * s) as i32,
                rect.y,
                tag_w,
                rect.h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: 9.5 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Right,
                },
            );
            self.hit_right.push((rect, idx));
        }
    }
}

/// Executes an overlay action. Returns `true` if the overlay should close, or `Some(OverlayKind)` to switch.
pub fn execute_action(action: OverlayAction, current_query: &mut String) -> Option<OverlayKind> {
    match action {
        OverlayAction::Spawn(cmd) => {
            ipc_client::spawn(&cmd);
            None
        }
        OverlayAction::FocusWindow(id) => {
            ipc_client::focus_window(id);
            None
        }
        OverlayAction::SetScale(scale) => {
            ipc_client::set_scale(scale);
            None
        }
        OverlayAction::ShowDesktop => {
            ipc_client::show_desktop();
            None
        }
        OverlayAction::Reload => {
            ipc_client::reload();
            None
        }
        OverlayAction::OpenLauncher => Some(OverlayKind::Launcher),
        OverlayAction::CalcResult(res) => {
            let _ = vexel_ui::write_clipboard_text(&res);
            *current_query = res;
            None
        }
        OverlayAction::CopyEmoji(emoji) => {
            let _ = vexel_ui::write_clipboard_text(&emoji);
            None
        }
        OverlayAction::PowerAction(cmd) => {
            crate::run_power_action(cmd);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_and_start_menu_keep_outer_corners_cleanly_rounded() {
        let themes = [
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
                .expect("parse catppuccin-mocha theme"),
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml"))
                .expect("parse catppuccin-frappe theme"),
        ];
        let mut text = TextEngine::new();
        let mut icons = IconLoader::new();

        for theme in &themes {
            for kind in [OverlayKind::Launcher, OverlayKind::StartMenu] {
                let mut state = OverlayState::new(kind, &[], &[]);
                let (lw, lh) = state.logical_size();
                let (pw, ph) = (lw * 2, lh * 2);
                let mut canvas = Canvas::new(pw, ph).unwrap();
                state.render(&mut canvas, &mut text, &mut icons, theme, 2.0);

                let data = canvas.as_rgba_bytes();
                let alpha_at = |x: u32, y: u32| data[((y * pw + x) * 4 + 3) as usize];

                // Outer 3x3 corner pixels must stay completely transparent (no sharp header/footer bleed!)
                for dy in 0..3 {
                    for dx in 0..3 {
                        assert_eq!(
                            alpha_at(dx, dy),
                            0,
                            "{} {kind:?} top-left ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                        assert_eq!(
                            alpha_at(pw - 1 - dx, dy),
                            0,
                            "{} {kind:?} top-right ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                        assert_eq!(
                            alpha_at(dx, ph - 1 - dy),
                            0,
                            "{} {kind:?} bottom-left ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                        assert_eq!(
                            alpha_at(pw - 1 - dx, ph - 1 - dy),
                            0,
                            "{} {kind:?} bottom-right ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                    }
                }
            }
        }
    }
}
