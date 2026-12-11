use vexel_protocol::{Appearance, Theme, WindowInfo};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::apps::{fuzzy_score, DesktopApp};
use crate::calc::evaluate_math;
use crate::ipc_client;
use crate::taskbar::HitRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Launcher,
    StartMenu,
}

#[derive(Debug, Clone)]
pub enum OverlayAction {
    Spawn(String),
    FocusWindow(u64),
    SetTheme(String),
    SetScale(f32),
    ShowDesktop,
    Reload,
    OpenLauncher,
    CalcResult(String),
}

#[derive(Debug, Clone)]
pub struct OverlayItem {
    pub badge: String,
    pub title: String,
    pub subtitle: String,
    pub tag: &'static str,
    pub is_calc: bool,
    pub action: OverlayAction,
}

pub struct OverlayState {
    pub kind: OverlayKind,
    pub query: String,
    pub selected: usize,
    pub items: Vec<OverlayItem>,
    pub right_items: Vec<(String, String, OverlayAction)>,
    pub hit_items: Vec<(HitRect, usize)>,
    pub hit_right: Vec<(HitRect, usize)>,
    pub hovered_right: Option<usize>,
    pub render_scale: f32,
}

impl OverlayState {
    pub fn new(kind: OverlayKind, apps: &[DesktopApp], windows: &[WindowInfo]) -> Self {
        let right_items = vec![
            ("Slate Carbon".into(), "Dark".into(), OverlayAction::SetTheme("slate-carbon".into())),
            ("Frosted Fluent".into(), "Blur".into(), OverlayAction::SetTheme("frosted-fluent".into())),
            ("Crisp Daylight".into(), "Light".into(), OverlayAction::SetTheme("crisp-daylight".into())),
            ("Catppuccin Latte".into(), "Light".into(), OverlayAction::SetTheme("catppuccin-latte".into())),
            ("Catppuccin Frappé".into(), "Dark".into(), OverlayAction::SetTheme("catppuccin-frappe".into())),
            ("Catppuccin Macchiato".into(), "Dark".into(), OverlayAction::SetTheme("catppuccin-macchiato".into())),
            ("Catppuccin Mocha".into(), "Dark".into(), OverlayAction::SetTheme("catppuccin-mocha".into())),
            ("Desktop anzeigen".into(), "WM".into(), OverlayAction::ShowDesktop),
            ("Einstellungen".into(), "Super+I".into(), OverlayAction::Spawn("vexel-settings".into())),
            ("Bildschirm sperren".into(), "Super+L".into(), OverlayAction::Spawn("vexel-lock".into())),
            ("Config neu laden".into(), "KDL".into(), OverlayAction::Reload),
            ("Quick Launcher".into(), "Alt+Sp".into(), OverlayAction::OpenLauncher),
        ];

        let mut st = Self {
            kind,
            query: String::new(),
            selected: 0,
            items: Vec::new(),
            right_items,
            hit_items: Vec::new(),
            hit_right: Vec::new(),
            hovered_right: None,
            render_scale: 2.0,
        };
        st.rebuild_items(apps, windows);
        st
    }

    pub fn logical_size(&self) -> (u32, u32) {
        match self.kind {
            OverlayKind::Launcher => (580, 390),
            OverlayKind::StartMenu => (468, 412),
        }
    }

    pub fn mode_label(&self) -> &'static str {
        let q = self.query.trim();
        if q.starts_with('>') {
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
        let q = self.query.trim();
        let mut results: Vec<(i32, OverlayItem)> = Vec::new();

        let cmds = || -> Vec<OverlayItem> {
            vec![
                OverlayItem {
                    badge: "T1".into(),
                    title: "> Theme: Slate Carbon".into(),
                    subtitle: "Dark Precision UI".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("slate-carbon".into()),
                },
                OverlayItem {
                    badge: "T2".into(),
                    title: "> Theme: Frosted Fluent".into(),
                    subtitle: "Modern Acrylic Dark".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("frosted-fluent".into()),
                },
                OverlayItem {
                    badge: "T3".into(),
                    title: "> Theme: Crisp Daylight".into(),
                    subtitle: "High-Contrast Light".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("crisp-daylight".into()),
                },
                OverlayItem {
                    badge: "CL".into(),
                    title: "> Theme: Catppuccin Latte".into(),
                    subtitle: "Soothing Pastel Light".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("catppuccin-latte".into()),
                },
                OverlayItem {
                    badge: "CF".into(),
                    title: "> Theme: Catppuccin Frappé".into(),
                    subtitle: "Soothing Pastel Dark (Frappé)".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("catppuccin-frappe".into()),
                },
                OverlayItem {
                    badge: "CM".into(),
                    title: "> Theme: Catppuccin Macchiato".into(),
                    subtitle: "Soothing Pastel Dark (Macchiato)".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("catppuccin-macchiato".into()),
                },
                OverlayItem {
                    badge: "MO".into(),
                    title: "> Theme: Catppuccin Mocha".into(),
                    subtitle: "Soothing Pastel Dark (Mocha)".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetTheme("catppuccin-mocha".into()),
                },
                OverlayItem {
                    badge: "SC".into(),
                    title: "> Scale: 100% (1.0)".into(),
                    subtitle: "vexel-ctl ui scale 1.0".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetScale(1.0),
                },
                OverlayItem {
                    badge: "SC".into(),
                    title: "> Scale: 125% (1.25)".into(),
                    subtitle: "vexel-ctl ui scale 1.25".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetScale(1.25),
                },
                OverlayItem {
                    badge: "SC".into(),
                    title: "> Scale: 140% (1.4)".into(),
                    subtitle: "vexel-ctl ui scale 1.4".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetScale(1.4),
                },
                OverlayItem {
                    badge: "SC".into(),
                    title: "> Scale: 160% (1.6)".into(),
                    subtitle: "vexel-ctl ui scale 1.6".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::SetScale(1.6),
                },
                OverlayItem {
                    badge: "LK".into(),
                    title: "> Bildschirm sperren".into(),
                    subtitle: "VEXEL Lockscreen aktivieren (Super+L)".into(),
                    tag: "SYS",
                    is_calc: false,
                    action: OverlayAction::Spawn("vexel-lock".into()),
                },
                OverlayItem {
                    badge: "WM".into(),
                    title: "> Desktop anzeigen".into(),
                    subtitle: "Alle Fenster minimieren / wiederherstellen".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::ShowDesktop,
                },
                OverlayItem {
                    badge: "RL".into(),
                    title: "> Konfiguration neu laden".into(),
                    subtitle: "vexel.kdl & aktives Theme neu einlesen".into(),
                    tag: "CMD",
                    is_calc: false,
                    action: OverlayAction::Reload,
                },
            ]
        };

        if self.kind == OverlayKind::StartMenu {
            for app in apps {
                let hay = format!("{} {}", app.name, app.comment);
                if let Some(score) = fuzzy_score(q, &hay) {
                    results.push((
                        score,
                        OverlayItem {
                            badge: app.badge.clone(),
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
                results.sort_by(|a, b| b.0.cmp(&a.0));
            }
            self.items = results.into_iter().take(7).map(|(_, i)| i).collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            return;
        }

        // Launcher mode:
        if let Some((expr, formatted)) = evaluate_math(q) {
            results.push((
                2000,
                OverlayItem {
                    badge: "=".into(),
                    title: format!("{expr} = {formatted}"),
                    subtitle: "Live-Rechner · Enter übernimmt Ergebnis".into(),
                    tag: "CALC",
                    is_calc: true,
                    action: OverlayAction::CalcResult(formatted),
                },
            ));
        }

        if let Some(sub) = q.strip_prefix('>') {
            let sub = sub.trim();
            for cmd in cmds() {
                let hay = format!("{} {}", cmd.title, cmd.subtitle);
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
                    results.push((
                        score,
                        OverlayItem {
                            badge: "@".into(),
                            title: format!("@ {title}"),
                            subtitle: if w.minimized {
                                "Minimiert · Enter stellt wieder her".into()
                            } else {
                                "Offenes Fenster fokussieren".into()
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
                let hay = format!("{} {}", app.name, app.comment);
                if let Some(score) = fuzzy_score(q, &hay) {
                    results.push((
                        score + 50,
                        OverlayItem {
                            badge: app.badge.clone(),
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
                        results.push((
                            score + 30,
                            OverlayItem {
                                badge: "@".into(),
                                title: format!("@ {title}"),
                                subtitle: "Offenes Fenster fokussieren".into(),
                                tag: "WIN",
                                is_calc: false,
                                action: OverlayAction::FocusWindow(w.id),
                            },
                        ));
                    }
                }
                for cmd in cmds() {
                    if let Some(score) = fuzzy_score(q, &format!("{} {}", cmd.title, cmd.subtitle)) {
                        results.push((score, cmd));
                    }
                }
            }
        }

        if !q.is_empty() {
            results.sort_by(|a, b| b.0.cmp(&a.0));
        }
        self.items = results.into_iter().take(7).map(|(_, i)| i).collect();
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.items.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(len)) as usize;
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

    pub fn render(&mut self, canvas: &mut Canvas, text: &mut TextEngine, theme: &Theme, buf_scale: f32) {
        self.hit_items.clear();
        self.hit_right.clear();
        self.render_scale = buf_scale;

        match self.kind {
            OverlayKind::Launcher => self.render_launcher(canvas, text, theme, buf_scale),
            OverlayKind::StartMenu => self.render_start_menu(canvas, text, theme, buf_scale),
        }
    }

    fn render_launcher(&mut self, canvas: &mut Canvas, text: &mut TextEngine, theme: &Theme, s: f32) {
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let radius = (theme.geometry.popover_radius as f32 * s).max(6.0);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg_draw = if is_fluent { bg.with_alpha(228) } else { bg };
        let surf_draw = if is_fluent { surface.with_alpha(210) } else { surface };
        let pop_border = if is_fluent {
            Color::rgba(158, 184, 236, 70)
        } else {
            accent
        };

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, bg_draw);
        canvas.stroke_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, (1.5 * s).max(2.0), pop_border);

        // Top search bar
        let head_h = (52.0 * s).round() as i32;
        canvas.fill_rect(2.0, 2.0, (w - 4) as f32, (head_h - 2) as f32, surf_draw);
        canvas.fill_rect(2.0, head_h as f32, (w - 4) as f32, s.max(1.0), border);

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
        canvas.fill_rounded_rect(pill_x as f32, pill_y as f32, pill_w as f32, pill_h as f32, pill_h as f32 * 0.5, accent.with_alpha(45));
        canvas.stroke_rounded_rect(pill_x as f32, pill_y as f32, pill_w as f32, pill_h as f32, pill_h as f32 * 0.5, s.max(1.0), accent);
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
        let input_style = TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: 15.0 * s,
            bold: false,
            color: if self.query.is_empty() { text_mut } else { text_pri },
            align: TextAlign::Left,
        };
        let shown_text = if self.query.is_empty() {
            "Apps, = Rechner (2560/1.25), > Commands, @ Fenster..."
        } else {
            self.query.as_str()
        };
        text.draw_text(canvas, shown_text, input_x, 0, input_w, head_h, input_style);

        // Crisp accent cursor after typed text
        let cursor_offset = if self.query.is_empty() {
            0
        } else {
            text.measure_width(&self.query, input_style).round() as i32 + (2.0 * s) as i32
        };
        let cx = (input_x + cursor_offset).min(pill_x - (10.0 * s) as i32);
        let cy = (head_h as f32 * 0.25).round();
        let ch = (head_h as f32 * 0.50).round();
        canvas.fill_rect(cx as f32, cy, (2.0 * s).max(2.0), ch, accent);

        // Footer bar
        let foot_h = (30.0 * s).round() as i32;
        let foot_y = h - foot_h;
        canvas.fill_rect(2.0, foot_y as f32, (w - 4) as f32, (foot_h - 2) as f32, surface);
        canvas.fill_rect(2.0, foot_y as f32, (w - 4) as f32, s.max(1.0), border);
        text.draw_text(
            canvas,
            "↑↓ Auswahl   ↵ Ausführen   > Cmd   @ Fenster   = Rechnen   ESC",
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
            text.draw_text(
                canvas,
                "Keine Treffer — tippe > theme, @foot oder 144 * 16",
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
        for (idx, item) in self.items.iter().enumerate() {
            let ry = list_y + (idx as i32) * (row_h + row_gap);
            if ry + row_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: row_pad,
                y: ry,
                w: w - row_pad * 2,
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

            // Icon badge
            let bx = rect.x + (8.0 * s).round() as i32;
            let by = rect.y + (rect.h - badge_s) / 2;
            let badge_col = if item.is_calc { ok_col } else { accent };
            canvas.fill_rounded_rect(bx as f32, by as f32, badge_s as f32, badge_s as f32, 4.0 * s, surface);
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
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: 10.5 * s,
                    bold: true,
                    color: badge_col,
                    align: TextAlign::Center,
                },
            );

            // Tag pill right
            let tag_w = (44.0 * s).round() as i32;
            let tag_h = (18.0 * s).round() as i32;
            let tag_x = rect.x + rect.w - (10.0 * s).round() as i32 - tag_w;
            let tag_y = rect.y + (rect.h - tag_h) / 2;
            canvas.fill_rounded_rect(tag_x as f32, tag_y as f32, tag_w as f32, tag_h as f32, 3.0 * s, surface);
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
            text.draw_text(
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
            text.draw_text(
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
    }

    fn render_start_menu(&mut self, canvas: &mut Canvas, text: &mut TextEngine, theme: &Theme, s: f32) {
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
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
        let surf_draw = if is_fluent { surface.with_alpha(206) } else { surface };
        let pop_border = if is_fluent {
            Color::rgba(158, 184, 236, 62)
        } else {
            border
        };

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, bg_draw);
        canvas.stroke_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, s.max(1.0), pop_border);

        // Search header
        let head_h = (40.0 * s).round() as i32;
        let pad = (10.0 * s).round() as i32;
        canvas.fill_rect(1.0, 1.0, (w - 2) as f32, (head_h - 1) as f32, surf_draw);
        canvas.fill_rect(1.0, head_h as f32, (w - 2) as f32, s.max(1.0), border);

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
        let shown = if self.query.is_empty() {
            "Programme filtern..."
        } else {
            self.query.as_str()
        };
        text.draw_text(
            canvas,
            shown,
            pad + (18.0 * s).round() as i32,
            0,
            w - pad * 2 - (24.0 * s).round() as i32,
            head_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: 12.5 * s,
                bold: false,
                color: if self.query.is_empty() { text_mut } else { text_pri },
                align: TextAlign::Left,
            },
        );

        // Footer
        let foot_h = (30.0 * s).round() as i32;
        let foot_y = h - foot_h;
        canvas.fill_rect(1.0, foot_y as f32, (w - 2) as f32, (foot_h - 1) as f32, surface);
        canvas.fill_rect(1.0, foot_y as f32, (w - 2) as f32, s.max(1.0), border);
        text.draw_text(
            canvas,
            "VEXEL DE · Wayland",
            pad,
            foot_y,
            w / 2,
            foot_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 10.5 * s,
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            "ESC schließen",
            w / 2,
            foot_y,
            w / 2 - pad,
            foot_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 10.0 * s,
                bold: false,
                color: text_mut,
                align: TextAlign::Right,
            },
        );

        // Two-column body
        let body_y = head_h + 1;
        let body_h = foot_y - body_y;
        let split_x = (w as f32 * 0.56).round() as i32;
        canvas.fill_rect(split_x as f32, body_y as f32, s.max(1.0), body_h as f32, border);

        let sec_h = (22.0 * s).round() as i32;
        text.draw_text(
            canvas,
            "PROGRAMME",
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
        text.draw_text(
            canvas,
            "THEMES & SYSTEM",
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

        // Left column: Apps
        let row_h = (36.0 * s).round() as i32;
        let badge_s = (22.0 * s).round() as i32;
        let start_y = body_y + sec_h + (4.0 * s) as i32;
        for (idx, item) in self.items.iter().enumerate() {
            let ry = start_y + (idx as i32) * (row_h + (2.0 * s) as i32);
            if ry + row_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: (6.0 * s) as i32,
                y: ry,
                w: split_x - (12.0 * s) as i32,
                h: row_h,
            };
            if idx == self.selected {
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
            canvas.fill_rounded_rect(bx as f32, by as f32, badge_s as f32, badge_s as f32, 3.0 * s, surface);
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
            let tx = bx + badge_s + (7.0 * s) as i32;
            let tw = (rect.x + rect.w - tx - (6.0 * s) as i32).max(12);
            text.draw_text(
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

        // Right column: Quick Theme / System links
        let link_h = (23.0 * s).round() as i32;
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
                    color: if self.hovered_right == Some(idx) { text_pri } else { text_sec },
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
        OverlayAction::SetTheme(name) => {
            ipc_client::set_theme(&name);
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
            *current_query = format!("= {res}");
            Some(OverlayKind::Launcher)
        }
    }
}
