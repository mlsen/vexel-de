use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::taskbar::HitRect;
use crate::tray::{TrayItem, TrayMenuEntry, TrayMenuResponse};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupMenuAction {
    TrayMenuEvent {
        service: String,
        menu_path: String,
        item_id: i32,
    },
    /// Clicks a tray icon that has no place in the taskbar. `key` is that of the `TrayItem`.
    TrayItem {
        key: String,
        anchor_x: i32,
    },
    /// Shows a submenu of a tray menu, or goes `back` to the menu it belongs to.
    TraySubmenu {
        service: String,
        menu_path: String,
        anchor_x: i32,
        path: Vec<(i32, String)>,
        back: bool,
    },
    ToggleWindow(u64),
    MaximizeWindow(u64),
    ToggleSticky(u64),
    MoveToDesktop {
        id: u64,
        desktop: u8,
    },
    CloseWindow(u64),
    PinApp {
        name: String,
        exec: String,
        icon: String,
    },
    UnpinApp(String),
    Spawn(String),
    ShowDesktop,
    Reload,
    PowerAction(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupMenuEntry {
    Separator,
    Item {
        label: String,
        shortcut: Option<String>,
        enabled: bool,
        checked: bool,
        danger: bool,
        action: PopupMenuAction,
    },
}

/// The entries of a tray menu. A submenu starts with the way back to where it was opened.
pub fn tray_menu_entries(menu: TrayMenuResponse) -> Vec<PopupMenuEntry> {
    let submenu = |path: Vec<(i32, String)>, back: bool| PopupMenuAction::TraySubmenu {
        service: menu.service.clone(),
        menu_path: menu.menu_path.clone(),
        anchor_x: menu.anchor_x,
        path,
        back,
    };
    let mut entries = Vec::with_capacity(menu.entries.len() + 2);
    if let Some(((_, name), parents)) = menu.path.split_last() {
        entries.push(PopupMenuEntry::Item {
            label: format!("‹  {name}"),
            shortcut: None,
            enabled: true,
            checked: false,
            danger: false,
            action: submenu(parents.to_vec(), true),
        });
        entries.push(PopupMenuEntry::Separator);
    }
    for entry in menu.entries {
        entries.push(match entry {
            TrayMenuEntry::Separator => PopupMenuEntry::Separator,
            TrayMenuEntry::Item {
                id,
                label,
                enabled,
                checked,
                submenu: true,
            } => {
                let mut path = menu.path.clone();
                path.push((id, label.clone()));
                PopupMenuEntry::Item {
                    label,
                    shortcut: Some("›".into()),
                    enabled,
                    checked,
                    danger: false,
                    action: submenu(path, false),
                }
            }
            TrayMenuEntry::Item {
                id,
                label,
                enabled,
                checked,
                submenu: false,
            } => {
                let lower = label.to_ascii_lowercase();
                let danger = lower == "quit" || lower == "exit" || lower == "beenden";
                PopupMenuEntry::Item {
                    label,
                    shortcut: None,
                    enabled,
                    checked,
                    danger,
                    action: PopupMenuAction::TrayMenuEvent {
                        service: menu.service.clone(),
                        menu_path: menu.menu_path.clone(),
                        item_id: id,
                    },
                }
            }
        });
    }
    entries
}

/// Space around the rows, and inside them left and right, in layout units.
const PAD: f32 = 6.0;
const ROW_PAD: f32 = 8.0;
const CHECK_W: f32 = 16.0;

fn label_style(theme: &Theme, s: f32) -> TextStyle<'_> {
    TextStyle {
        font_family: Some(&theme.typography.ui_font),
        monospace: false,
        size: (12.0 * s).clamp(10.5, 36.0),
        bold: false,
        color: Color::WHITE,
        align: TextAlign::Left,
    }
}

fn shortcut_style(theme: &Theme, s: f32) -> TextStyle<'_> {
    TextStyle {
        font_family: Some(&theme.typography.mono_font),
        monospace: true,
        size: (10.0 * s).clamp(9.0, 28.0),
        bold: false,
        color: Color::WHITE,
        align: TextAlign::Right,
    }
}

/// Width of the right column of a row.
fn shortcut_width(text: &mut TextEngine, theme: &Theme, shortcut: Option<&str>, s: f32) -> i32 {
    shortcut.map_or(0, |sc| {
        let measured = text.measure_width(sc, shortcut_style(theme, s)).ceil() as i32;
        // Leaves the mark of a submenu a little room.
        measured.max((14.0 * s).round() as i32)
    })
}

/// The tray icons that have no place in the taskbar.
pub fn tray_overflow_entries(items: &[TrayItem], anchor_x: i32) -> Vec<PopupMenuEntry> {
    items
        .iter()
        .map(|item| {
            let title = item.display_title();
            PopupMenuEntry::Item {
                label: if title.is_empty() {
                    item.short_label()
                } else {
                    title
                },
                shortcut: None,
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::TrayItem {
                    key: item.key.clone(),
                    anchor_x,
                },
            }
        })
        .collect()
}

pub struct PopupMenuState {
    pub entries: Vec<PopupMenuEntry>,
    pub hovered: Option<usize>,
    pub scroll_offset: usize,
    pub hit_zones: Vec<(HitRect, usize)>,
    pub render_scale: f32,
}

impl PopupMenuState {
    pub fn new(entries: Vec<PopupMenuEntry>) -> Self {
        Self {
            entries: sanitize_entries(entries),
            hovered: None,
            scroll_offset: 0,
            hit_zones: Vec::new(),
            render_scale: 2.0,
        }
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max_off = self.entries.len().saturating_sub(10);
        if max_off == 0 {
            self.scroll_offset = 0;
            return;
        }
        self.scroll_offset =
            (self.scroll_offset as isize + delta).clamp(0, max_off as isize) as usize;
    }

    pub fn select_edge(&mut self, first: bool) {
        let iter = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                PopupMenuEntry::Item { enabled: true, .. } => Some(i),
                _ => None,
            });
        self.hovered = if first { iter.min() } else { iter.max() };
        if let Some(h) = self.hovered {
            if h < self.scroll_offset {
                self.scroll_offset = h;
            } else if h >= self.scroll_offset + 12 {
                self.scroll_offset = h.saturating_sub(11);
            }
        }
    }

    /// Size of the menu surface. It gets as wide as its longest row: a shortcut is always shown
    /// in full, a label without one (the title of a window) is shortened at some point.
    pub fn logical_size(&self, text: &mut TextEngine, theme: &Theme) -> (u32, u32) {
        // Text gets wider in proportion, so any scale will do.
        let s = vexel_ui::ui_layout_scale(2.0);
        let mut w: f32 = 192.0;
        let mut h: u32 = 12;
        for entry in &self.entries {
            match entry {
                PopupMenuEntry::Separator => h += 9,
                PopupMenuEntry::Item {
                    label,
                    shortcut,
                    checked,
                    ..
                } => {
                    let label_w = text.measure_width(label, label_style(theme, s)) * 1.02;
                    let check_w = if *checked { CHECK_W } else { 0.0 };
                    let sc_w = shortcut_width(text, theme, shortcut.as_deref(), s) as f32;
                    let gap = if shortcut.is_some() { 12.0 } else { 0.0 };
                    let row = (label_w + sc_w) / s + check_w + gap + 2.0 * (PAD + ROW_PAD) + 2.0;
                    let max: f32 = if shortcut.is_some() { 420.0 } else { 300.0 };
                    w = w.max(row.min(max));
                    h += 28;
                }
            }
        }
        (
            vexel_ui::scale_logical_u32(w.ceil() as u32),
            vexel_ui::scale_logical_u32(h.clamp(38, 420)),
        )
    }

    pub fn hit_test(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_zones {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    /// What a click at this position does.
    pub fn action_at(&self, px: f64, py: f64) -> Option<PopupMenuAction> {
        match self.entries.get(self.hit_test(px, py)?) {
            Some(PopupMenuEntry::Item {
                enabled: true,
                action,
                ..
            }) => Some(action.clone()),
            _ => None,
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let enabled: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                PopupMenuEntry::Item { enabled: true, .. } => Some(i),
                _ => None,
            })
            .collect();
        if enabled.is_empty() {
            self.hovered = None;
            return;
        }
        let next = match self
            .hovered
            .and_then(|cur| enabled.iter().position(|&i| i == cur))
        {
            Some(pos) => {
                let len = enabled.len() as isize;
                let np = (pos as isize + delta).rem_euclid(len) as usize;
                enabled[np]
            }
            None => {
                if delta >= 0 {
                    enabled[0]
                } else {
                    *enabled.last().unwrap()
                }
            }
        };
        self.hovered = Some(next);
        if next < self.scroll_offset {
            self.scroll_offset = next;
        } else if next >= self.scroll_offset + 12 {
            self.scroll_offset = next.saturating_sub(11);
        }
    }

    /// What the right (`forward`) and left arrow keys do in a menu with submenus.
    pub fn submenu_action(&self, forward: bool) -> Option<PopupMenuAction> {
        let is = |action: &PopupMenuAction, want_back: bool| matches!(action, PopupMenuAction::TraySubmenu { back, .. } if *back == want_back);
        if forward {
            return self.selected_action().filter(|a| is(a, false));
        }
        self.entries.iter().find_map(|e| match e {
            PopupMenuEntry::Item { action, .. } if is(action, true) => Some(action.clone()),
            _ => None,
        })
    }

    /// Whether this is the given tray menu or one of its submenus.
    pub fn shows_tray_menu(&self, of_service: &str, of_path: &str) -> bool {
        self.entries.iter().any(|e| {
            matches!(
                e,
                PopupMenuEntry::Item {
                    action: PopupMenuAction::TraySubmenu { service, menu_path, .. },
                    ..
                } if service == of_service && menu_path == of_path
            )
        })
    }

    pub fn selected_action(&self) -> Option<PopupMenuAction> {
        let idx = self.hovered?;
        match self.entries.get(idx) {
            Some(PopupMenuEntry::Item {
                enabled: true,
                action,
                ..
            }) => Some(action.clone()),
            _ => None,
        }
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255))
            .with_alpha(if is_fluent { 232 } else { 250 });
        let border = if is_fluent {
            Color::rgba(158, 184, 236, 68)
        } else {
            Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_mut =
            Color::from_hex_or(&theme.colors.text_muted, Color::rgba(110, 118, 136, 255));

        let hover_bg = if theme.meta.appearance == Appearance::Light {
            Color::rgba(15, 23, 42, 18)
        } else {
            accent.with_alpha(46)
        };
        let danger_hover_bg = err_col.with_alpha(46);

        let ui_font = theme.typography.ui_font.clone();
        let radius = (theme.geometry.popover_radius.max(6) as f32) * s;
        let item_r = (4.0 * s).clamp(3.0, 7.0);
        let pad = (PAD * s).round() as i32;
        let row_h = (28.0 * s).round() as i32;
        let sep_h = (9.0 * s).round() as i32;

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, bg);
        canvas.stroke_rounded_rect(
            0.0,
            0.0,
            w as f32,
            h as f32,
            radius,
            (1.0 * s).max(1.0),
            border,
        );

        let mut y = pad;
        let max_off = self.entries.len().saturating_sub(10);
        let skip = self.scroll_offset.min(max_off);
        for (idx, entry) in self.entries.iter().enumerate().skip(skip) {
            match entry {
                PopupMenuEntry::Separator => {
                    if y + sep_h > h - pad + 2 {
                        break;
                    }
                    let sy = y + sep_h / 2;
                    canvas.fill_rect(
                        (pad + (4.0 * s) as i32) as f32,
                        sy as f32,
                        (w - pad * 2 - (8.0 * s) as i32).max(1) as f32,
                        (1.0 * s).max(1.0),
                        border,
                    );
                    y += sep_h;
                }
                PopupMenuEntry::Item {
                    label,
                    shortcut,
                    enabled,
                    checked,
                    danger,
                    ..
                } => {
                    if y + row_h > h - pad + 2 {
                        break;
                    }
                    let rect = HitRect {
                        x: pad,
                        y,
                        w: (w - pad * 2).max(16),
                        h: row_h,
                    };
                    let is_hov = *enabled && self.hovered == Some(idx);
                    if is_hov {
                        canvas.fill_rounded_rect(
                            rect.x as f32,
                            rect.y as f32,
                            rect.w as f32,
                            rect.h as f32,
                            item_r,
                            if *danger { danger_hover_bg } else { hover_bg },
                        );
                    }

                    let check_w = (CHECK_W * s).round() as i32;
                    if *checked {
                        text.draw_text(
                            canvas,
                            "✓",
                            rect.x + (4.0 * s) as i32,
                            rect.y,
                            check_w,
                            rect.h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: (11.5 * s).clamp(10.0, 32.0),
                                bold: true,
                                color: accent,
                                align: TextAlign::Center,
                            },
                        );
                    }

                    let sc_w = shortcut_width(text, theme, shortcut.as_deref(), s);
                    let lbl_x = rect.x + (ROW_PAD * s) as i32 + if *checked { check_w } else { 0 };
                    let lbl_w = (rect.x + rect.w - lbl_x - sc_w - (ROW_PAD * s) as i32).max(16);
                    let fg = if !*enabled {
                        text_mut
                    } else if *danger {
                        err_col
                    } else {
                        text_pri
                    };

                    text.draw_text_ellipsized(
                        canvas,
                        label,
                        lbl_x,
                        rect.y,
                        lbl_w,
                        rect.h,
                        TextStyle {
                            color: fg,
                            ..label_style(theme, s)
                        },
                    );

                    if let Some(sc) = shortcut {
                        text.draw_text(
                            canvas,
                            sc,
                            rect.x + rect.w - sc_w - (ROW_PAD * s) as i32,
                            rect.y,
                            sc_w,
                            rect.h,
                            TextStyle {
                                color: text_mut,
                                ..shortcut_style(theme, s)
                            },
                        );
                    }

                    if *enabled {
                        self.hit_zones.push((rect, idx));
                    }
                    y += row_h;
                }
            }
        }
    }
}

fn sanitize_entries(entries: Vec<PopupMenuEntry>) -> Vec<PopupMenuEntry> {
    let mut out: Vec<PopupMenuEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            PopupMenuEntry::Separator => {
                if !out.is_empty() && !matches!(out.last(), Some(PopupMenuEntry::Separator)) {
                    out.push(PopupMenuEntry::Separator);
                }
            }
            item => out.push(item),
        }
    }
    while matches!(out.last(), Some(PopupMenuEntry::Separator)) {
        out.pop();
    }
    out
}

/// Renders a crisp floating tooltip pill — or, when `thumb` is present, a Windows-style
/// live window preview card (title header + aspect-preserved RGBA window thumbnail).
pub fn render_tooltip(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    theme: &Theme,
    label: &str,
    thumb: Option<(u32, u32, &[u8])>,
    buf_scale: f32,
) {
    let w = canvas.width() as i32;
    let h = canvas.height() as i32;
    let s = vexel_ui::ui_layout_scale(buf_scale);

    let is_fluent = theme.effects.blur_radius > 0;
    let bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255))
        .with_alpha(if is_fluent { 226 } else { 248 });
    let border = if is_fluent {
        Color::rgba(158, 184, 236, 72)
    } else {
        Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255))
    };
    let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
    let ui_font = theme.typography.ui_font.clone();
    let radius = (6.0 * s).clamp(4.0, 10.0);

    canvas.clear(Color::TRANSPARENT);
    canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, bg);
    canvas.stroke_rounded_rect(
        0.0,
        0.0,
        w as f32,
        h as f32,
        radius,
        (1.0 * s).max(1.0),
        border,
    );

    if let Some((tw, th, rgba)) = thumb {
        let pad = (8.0 * s).round() as i32;
        let hdr_h = (24.0 * s).round() as i32;
        text.draw_text_ellipsized(
            canvas,
            label,
            pad,
            (2.0 * s) as i32,
            (w - pad * 2).max(12),
            hdr_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (11.2 * s).clamp(10.0, 30.0),
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        let box_x = pad;
        let box_y = hdr_h + (4.0 * s) as i32;
        let box_w = (w - pad * 2).max(16);
        let box_h = (h - box_y - pad).max(16);
        let scale = (box_w as f32 / tw.max(1) as f32).min(box_h as f32 / th.max(1) as f32);
        let draw_w = ((tw as f32 * scale).round() as i32).clamp(8, box_w);
        let draw_h = ((th as f32 * scale).round() as i32).clamp(8, box_h);
        let draw_x = box_x + (box_w - draw_w) / 2;
        let draw_y = box_y + (box_h - draw_h) / 2;
        canvas.draw_rgba_scaled(rgba, tw, th, draw_x, draw_y, draw_w, draw_h);
        canvas.stroke_rounded_rect(
            draw_x as f32,
            draw_y as f32,
            draw_w as f32,
            draw_h as f32,
            (3.0 * s).clamp(2.0, 6.0),
            (1.0 * s).max(1.0),
            border,
        );
    } else {
        text.draw_text_ellipsized(
            canvas,
            label,
            (8.0 * s) as i32,
            0,
            (w - (16.0 * s) as i32).max(12),
            h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (11.2 * s).clamp(10.0, 32.0),
                bold: false,
                color: text_pri,
                align: TextAlign::Center,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_leading_trailing_and_duplicate_separators() {
        let menu = PopupMenuState::new(vec![
            PopupMenuEntry::Separator,
            PopupMenuEntry::Item {
                label: "Open".into(),
                shortcut: None,
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::ShowDesktop,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Separator,
            PopupMenuEntry::Item {
                label: "Quit".into(),
                shortcut: None,
                enabled: true,
                checked: false,
                danger: true,
                action: PopupMenuAction::Reload,
            },
            PopupMenuEntry::Separator,
        ]);
        assert_eq!(menu.entries.len(), 3);
        assert!(matches!(menu.entries[1], PopupMenuEntry::Separator));
    }

    #[test]
    fn tray_submenus_lead_in_and_back_out() {
        let item = |id, label: &str, submenu| TrayMenuEntry::Item {
            id,
            label: label.into(),
            enabled: true,
            checked: false,
            submenu,
        };
        let response = |path: Vec<(i32, String)>, entries| TrayMenuResponse {
            service: ":1.5".into(),
            menu_path: "/Menu".into(),
            anchor_x: 40,
            in_place: !path.is_empty(),
            path,
            entries,
        };
        let target = |action: PopupMenuAction| match action {
            PopupMenuAction::TraySubmenu { path, .. } => path,
            other => panic!("{other:?}"),
        };

        let mut menu = PopupMenuState::new(tray_menu_entries(response(
            Vec::new(),
            vec![item(1, "Settings", false), item(2, "VPN", true)],
        )));
        assert_eq!(menu.entries.len(), 2);
        assert_eq!(menu.submenu_action(false), None);
        menu.hovered = Some(0);
        assert_eq!(menu.submenu_action(true), None);
        assert!(menu.shows_tray_menu(":1.5", "/Menu"));
        assert!(!menu.shows_tray_menu(":1.6", "/Menu"));
        menu.hovered = Some(1);
        let vpn = target(menu.submenu_action(true).unwrap());
        assert_eq!(vpn, [(2, "VPN".to_string())]);

        let menu = PopupMenuState::new(tray_menu_entries(response(
            vpn,
            vec![item(21, "Office", false), item(22, "More", true)],
        )));
        // Back, separator, two entries.
        assert_eq!(menu.entries.len(), 4);
        assert!(menu.shows_tray_menu(":1.5", "/Menu"));
        assert!(target(menu.submenu_action(false).unwrap()).is_empty());
        assert!(matches!(
            &menu.entries[2],
            PopupMenuEntry::Item {
                action: PopupMenuAction::TrayMenuEvent { item_id: 21, .. },
                ..
            }
        ));
    }

    #[test]
    fn renders_window_preview_tooltip_with_thumbnail() {
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml"))
            .expect("bundled theme");
        let mut canvas = Canvas::new(236, 164).expect("canvas");
        let mut text = TextEngine::new();
        let thumb = vec![120u8; 64 * 40 * 4];
        render_tooltip(
            &mut canvas,
            &mut text,
            &theme,
            "VEXEL Terminal",
            Some((64, 40, &thumb)),
            1.0,
        );
        // Thumbnail region should have non-zero painted pixels
        let center_off = ((100 * 236 + 118) * 4) as usize;
        assert!(canvas.as_rgba_bytes()[center_off + 3] > 0);
    }

    #[test]
    fn shortcuts_and_their_labels_are_not_cut_off() {
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let mut text = TextEngine::new();
        let item = |label: &str, shortcut: Option<&str>| PopupMenuEntry::Item {
            label: label.into(),
            shortcut: shortcut.map(Into::into),
            enabled: true,
            checked: true,
            danger: false,
            action: PopupMenuAction::Reload,
        };
        for (label, shortcut) in [
            ("Terminal", "Super+Return"),
            ("Konfiguration neu laden", "Super+Shift+R"),
        ] {
            let menu = PopupMenuState::new(vec![item(label, Some(shortcut))]);
            let (w, _) = menu.logical_size(&mut text, &theme);
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let s = vexel_ui::ui_layout_scale(scale);
                let column = shortcut_width(&mut text, &theme, Some(shortcut), s) as f32;
                assert!(column >= text.measure_width(shortcut, shortcut_style(&theme, s)));
                let label_w = text.measure_width(label, label_style(&theme, s));
                let used = label_w + column + (CHECK_W + 2.0 * (PAD + ROW_PAD)) * s;
                assert!(used <= w as f32 * scale, "{label} at {scale}: {used} > {w}");
            }
        }
        // The title of a window does not make the menu any wider than before.
        let title = PopupMenuState::new(vec![item(&"long title ".repeat(20), None)]);
        assert_eq!(
            title.logical_size(&mut text, &theme).0,
            vexel_ui::scale_logical_u32(300)
        );
    }
}
