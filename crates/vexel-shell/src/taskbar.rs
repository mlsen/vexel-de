use vexel_protocol::{Appearance, Theme, WindowInfo};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::tray::TrayItem;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl HitRect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        let x = px.round() as i32;
        let y = py.round() as i32;
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarHit {
    StartBtn,
    LauncherBtn,
    TaskBtn(u64),
    TelemetryBtn,
    TrayBtn(usize),
    QuickSettingsBtn,
    ShowDesktop,
}

pub struct TaskbarState {
    pub theme: Theme,
    pub windows: Vec<WindowInfo>,
    pub tray_items: Vec<TrayItem>,
    pub wm_pss_kib: u64,
    pub shell_pss_kib: u64,
    pub clock_time: String,
    pub clock_date: String,
    pub hovered: Option<TaskbarHit>,
    pub start_open: bool,
    pub launcher_open: bool,
    pub quick_settings_open: bool,
    pub volume_pct: u8,
    pub muted: bool,
    pub net_online: bool,
    pub dnd: bool,
    pub notification_count: usize,
    pub show_telemetry: bool,
    pub hit_zones: Vec<(HitRect, TaskbarHit)>,
    pub render_scale: f32,
}

impl TaskbarState {
    pub fn new(theme: Theme, clock_time: String, clock_date: String, show_telemetry: bool) -> Self {
        Self {
            theme,
            windows: Vec::new(),
            tray_items: Vec::new(),
            wm_pss_kib: 0,
            shell_pss_kib: 0,
            clock_time,
            clock_date,
            hovered: None,
            start_open: false,
            launcher_open: false,
            quick_settings_open: false,
            volume_pct: 65,
            muted: false,
            net_online: true,
            dnd: false,
            notification_count: 0,
            show_telemetry,
            hit_zones: Vec::new(),
            render_scale: 2.0,
        }
    }

    pub fn hit_test(&self, px: f64, py: f64) -> Option<TaskbarHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in &self.hit_zones {
            if rect.contains(px * s, py * s) {
                return Some(*hit);
            }
        }
        None
    }

    pub fn render(&mut self, canvas: &mut Canvas, text: &mut TextEngine, buf_scale: f32) {
        self.hit_zones.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = buf_scale.clamp(1.0, 3.0);

        let is_fluent = self.theme.effects.blur_radius > 0;
        let bg_raw = Color::from_hex_or(&self.theme.colors.taskbar, Color::rgba(17, 19, 25, 255));
        let bg = if is_fluent { bg_raw.with_alpha(202) } else { bg_raw };
        let surface_raw = Color::from_hex_or(&self.theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let surface = if is_fluent { surface_raw.with_alpha(188) } else { surface_raw };
        let border = if is_fluent {
            Color::rgba(158, 184, 236, 54)
        } else {
            Color::from_hex_or(&self.theme.colors.border, Color::rgba(40, 45, 59, 255))
        };
        let accent = Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let text_pri = Color::from_hex_or(&self.theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(&self.theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
        let text_mut = Color::from_hex_or(&self.theme.colors.text_muted, Color::rgba(96, 105, 125, 255));

        let hover_col = if self.theme.meta.appearance == Appearance::Light {
            Color::rgba(15, 23, 42, 18)
        } else if is_fluent {
            Color::rgba(160, 186, 240, 30)
        } else {
            Color::rgba(255, 255, 255, 20)
        };
        let accent_soft = accent.with_alpha(if is_fluent { 54 } else { 44 });

        let ui_font = self.theme.typography.ui_font.clone();
        let mono_font = self.theme.typography.mono_font.clone();
        let ui_size = (self.theme.typography.base_size * s * 0.94).clamp(11.0, 44.0);
        let small_size = (self.theme.typography.base_size * s * 0.80).clamp(9.5, 36.0);
        let mono_size = (self.theme.typography.mono_size * s * 0.88).clamp(10.0, 40.0);

        // Background & crisp 1px top border
        canvas.clear(bg);
        canvas.fill_rect(0.0, 0.0, w as f32, s.round().max(1.0), border);

        let pad_x = (6.0 * s).round() as i32;
        let item_h = (h - (8.0 * s).round() as i32).max(22);
        let item_y = 1 + (h - 1 - item_h) / 2;
        let radius = ((self.theme.geometry.window_radius as f32 * 0.78) * s).clamp(3.0, 10.0);
        let gap = (5.0 * s).round() as i32;

        // -----------------------------------------------------------------
        // RIGHT SIDE (computed first so we know exact space left for tasks!)
        // -----------------------------------------------------------------
        let sliver_w = (10.0 * s).round() as i32;
        let sliver_rect = HitRect {
            x: w - sliver_w,
            y: 1,
            w: sliver_w,
            h: h - 1,
        };
        if self.hovered == Some(TaskbarHit::ShowDesktop) {
            canvas.fill_rect(
                sliver_rect.x as f32,
                sliver_rect.y as f32,
                sliver_rect.w as f32,
                sliver_rect.h as f32,
                accent_soft,
            );
        }
        canvas.fill_rect(sliver_rect.x as f32, 4.0, 1.0, (h - 8).max(4) as f32, border);
        self.hit_zones.push((sliver_rect, TaskbarHit::ShowDesktop));

        // Clock (HH:MM + DD.MM.YYYY)
        let clock_w = (88.0 * s).round() as i32;
        let clock_x = sliver_rect.x - gap - clock_w;
        let half_h = (h - 2) / 2;
        text.draw_text(
            canvas,
            &self.clock_time,
            clock_x,
            2,
            clock_w - 4,
            half_h + 1,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: mono_size,
                bold: true,
                color: text_pri,
                align: TextAlign::Right,
            },
        );
        text.draw_text(
            canvas,
            &self.clock_date,
            clock_x,
            2 + half_h - 1,
            clock_w - 4,
            half_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (small_size * 0.90).max(9.0),
                bold: false,
                color: text_sec,
                align: TextAlign::Right,
            },
        );

        let sep_r_x = clock_x - gap;
        canvas.fill_rect(sep_r_x as f32, (item_y + 4) as f32, 1.0, (item_h - 8).max(6) as f32, border);

        // Quick Settings Cluster Pill (Audio · Network · DND / Notification Badge)
        let vol_lbl = if self.muted {
            "MUTE".to_string()
        } else {
            format!("VOL {}%", self.volume_pct)
        };
        let net_lbl = if self.net_online { "NET" } else { "OFF" };
        let qs_txt = if self.dnd {
            format!("{vol_lbl}  ·  {net_lbl}  ·  DND")
        } else {
            format!("{vol_lbl}  ·  {net_lbl}")
        };
        let qs_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: (small_size * 0.94).max(9.5),
            bold: self.quick_settings_open,
            color: if self.quick_settings_open { accent } else { text_pri },
            align: TextAlign::Left,
        };
        let badge_extra = if self.notification_count > 0 {
            (24.0 * s).round() as i32
        } else {
            0
        };
        let qs_txt_w = text.measure_width(&qs_txt, qs_style).ceil() as i32;
        let qs_w = (qs_txt_w + (18.0 * s).round() as i32 + badge_extra).max((88.0 * s).round() as i32);
        let qs_rect = HitRect {
            x: sep_r_x - gap - qs_w,
            y: item_y,
            w: qs_w,
            h: item_h,
        };
        if self.quick_settings_open {
            canvas.fill_rounded_rect(
                qs_rect.x as f32,
                qs_rect.y as f32,
                qs_rect.w as f32,
                qs_rect.h as f32,
                radius,
                accent_soft,
            );
            canvas.stroke_rounded_rect(
                qs_rect.x as f32,
                qs_rect.y as f32,
                qs_rect.w as f32,
                qs_rect.h as f32,
                radius,
                (1.0 * s).max(1.0),
                accent,
            );
        } else if self.hovered == Some(TaskbarHit::QuickSettingsBtn) {
            canvas.fill_rounded_rect(
                qs_rect.x as f32,
                qs_rect.y as f32,
                qs_rect.w as f32,
                qs_rect.h as f32,
                radius,
                hover_col,
            );
        }
        text.draw_text(
            canvas,
            &qs_txt,
            qs_rect.x + (9.0 * s).round() as i32,
            qs_rect.y,
            qs_txt_w + (6.0 * s).round() as i32,
            qs_rect.h,
            qs_style,
        );
        if self.notification_count > 0 {
            let b_sz = (18.0 * s).round() as i32;
            let bx = qs_rect.x + qs_rect.w - b_sz - (6.0 * s).round() as i32;
            let by = qs_rect.y + (qs_rect.h - b_sz) / 2;
            canvas.fill_rounded_rect(
                bx as f32,
                by as f32,
                b_sz as f32,
                b_sz as f32,
                (b_sz as f32) * 0.5,
                accent,
            );
            let cnt_str = if self.notification_count > 9 {
                "9+".to_string()
            } else {
                self.notification_count.to_string()
            };
            let accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
            text.draw_text(
                canvas,
                &cnt_str,
                bx,
                by,
                b_sz,
                b_sz,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_size * 0.80).max(8.5),
                    bold: true,
                    color: accent_txt,
                    align: TextAlign::Center,
                },
            );
        }
        self.hit_zones.push((qs_rect, TaskbarHit::QuickSettingsBtn));

        // SNI System Tray icons (just left of Quick Settings on primary bar)
        let mut next_right_x = qs_rect.x - gap;
        if self.show_telemetry && !self.tray_items.is_empty() {
            let tray_btn_s = (item_h - (2.0 * s).round() as i32).clamp(22, (30.0 * s).round() as i32);
            let tray_y = item_y + (item_h - tray_btn_s) / 2;
            let tray_gap = (4.0 * s).round() as i32;
            let max_tray = self.tray_items.len().min(6);
            let err_col = Color::from_hex_or(&self.theme.colors.err, Color::rgba(229, 91, 105, 255));

            for idx in (0..max_tray).rev() {
                let item = &self.tray_items[idx];
                let tx = next_right_x - tray_btn_s;
                let rect = HitRect {
                    x: tx,
                    y: tray_y,
                    w: tray_btn_s,
                    h: tray_btn_s,
                };
                if self.hovered == Some(TaskbarHit::TrayBtn(idx)) {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        hover_col,
                    );
                }
                if let Some(ref pix) = item.pixmap {
                    let inset = (4.0 * s).round() as i32;
                    let icon_s = (tray_btn_s - inset * 2).max(12);
                    canvas.draw_rgba_scaled(
                        &pix.rgba,
                        pix.width,
                        pix.height,
                        rect.x + inset,
                        rect.y + inset,
                        icon_s,
                        icon_s,
                    );
                } else {
                    canvas.fill_rounded_rect(
                        rect.x as f32 + (2.0 * s),
                        rect.y as f32 + (2.0 * s),
                        rect.w as f32 - (4.0 * s),
                        rect.h as f32 - (4.0 * s),
                        (4.0 * s).clamp(2.0, 6.0),
                        surface,
                    );
                    let lbl = item.short_label();
                    text.draw_text(
                        canvas,
                        &lbl,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_size * 0.78).max(8.5),
                            bold: true,
                            color: text_pri,
                            align: TextAlign::Center,
                        },
                    );
                }
                if item.needs_attention {
                    let dot = (5.0 * s).round();
                    canvas.fill_rounded_rect(
                        (rect.x + rect.w) as f32 - dot - (2.0 * s),
                        rect.y as f32 + (2.0 * s),
                        dot,
                        dot,
                        dot * 0.5,
                        err_col,
                    );
                }
                self.hit_zones.push((rect, TaskbarHit::TrayBtn(idx)));
                next_right_x = tx - tray_gap;
            }
            next_right_x -= (2.0 * s).round() as i32;
        }

        // Live PSS Telemetry pill ("DE 36M  WM 26M  SH 10M")
        let wm_mib = (self.wm_pss_kib + 512) / 1024;
        let sh_mib = (self.shell_pss_kib + 512) / 1024;
        let total_mib = wm_mib + sh_mib;
        let telemetry_txt = format!("DE {}M  WM {}M  SH {}M", total_mib, wm_mib, sh_mib);
        let tele_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: (small_size * 0.96).max(9.5),
            bold: false,
            color: text_sec,
            align: TextAlign::Right,
        };
        let tele_w = (text.measure_width(&telemetry_txt, tele_style).ceil() as i32 + (14.0 * s) as i32).max(90);
        let right_boundary = if self.show_telemetry && w > (760.0 * s) as i32 {
            let tele_x = next_right_x - gap - tele_w;
            let tele_rect = HitRect {
                x: tele_x,
                y: item_y,
                w: tele_w,
                h: item_h,
            };
            if self.hovered == Some(TaskbarHit::TelemetryBtn) {
                canvas.fill_rounded_rect(
                    tele_rect.x as f32,
                    tele_rect.y as f32,
                    tele_rect.w as f32,
                    tele_rect.h as f32,
                    radius,
                    hover_col,
                );
            }
            let tele_draw_style = TextStyle {
                align: TextAlign::Center,
                color: if self.hovered == Some(TaskbarHit::TelemetryBtn) {
                    text_pri
                } else {
                    text_sec
                },
                ..tele_style
            };
            text.draw_text(
                canvas,
                &telemetry_txt,
                tele_x,
                item_y,
                tele_w,
                item_h,
                tele_draw_style,
            );
            self.hit_zones.push((tele_rect, TaskbarHit::TelemetryBtn));
            tele_x - gap
        } else {
            next_right_x - gap
        };

        // -----------------------------------------------------------------
        // LEFT SIDE: Start Button + Launcher Trigger + Live Window Tasks
        // -----------------------------------------------------------------
        let mut cursor_x = pad_x;

        // 1. Start Button
        let start_w = (76.0 * s).round() as i32;
        let start_rect = HitRect {
            x: cursor_x,
            y: item_y,
            w: start_w,
            h: item_h,
        };
        if self.start_open {
            canvas.fill_rounded_rect(
                start_rect.x as f32,
                start_rect.y as f32,
                start_rect.w as f32,
                start_rect.h as f32,
                radius,
                accent_soft,
            );
        } else if self.hovered == Some(TaskbarHit::StartBtn) {
            canvas.fill_rounded_rect(
                start_rect.x as f32,
                start_rect.y as f32,
                start_rect.w as f32,
                start_rect.h as f32,
                radius,
                hover_col,
            );
        }
        // 2x2 VEXEL accent start glyph
        let g_cell = (5.5 * s).round().max(4.0);
        let g_gap = (2.0 * s).round().max(1.0);
        let g_total = g_cell * 2.0 + g_gap;
        let gx = start_rect.x as f32 + (9.0 * s);
        let gy = start_rect.y as f32 + (start_rect.h as f32 - g_total) * 0.5;
        canvas.fill_rect(gx, gy, g_cell, g_cell, accent);
        canvas.fill_rect(gx + g_cell + g_gap, gy, g_cell, g_cell, accent);
        canvas.fill_rect(gx, gy + g_cell + g_gap, g_cell, g_cell, accent);
        canvas.fill_rect(gx + g_cell + g_gap, gy + g_cell + g_gap, g_cell, g_cell, accent);

        let start_lbl_x = (gx + g_total + 7.0 * s).round() as i32;
        text.draw_text(
            canvas,
            "Start",
            start_lbl_x,
            start_rect.y,
            start_rect.x + start_rect.w - start_lbl_x - 4,
            start_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: ui_size,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        self.hit_zones.push((start_rect, TaskbarHit::StartBtn));
        cursor_x += start_w + gap;

        // 2. Launcher Trigger Pill ("Suchen..." + kbd chip like Mockup `.tb-search-btn`)
        let search_w = (146.0 * s).round() as i32;
        if cursor_x + search_w + 120 < right_boundary {
            let search_rect = HitRect {
                x: cursor_x,
                y: item_y + 1,
                w: search_w,
                h: (item_h - 2).max(18),
            };
            let s_border = if self.launcher_open || self.hovered == Some(TaskbarHit::LauncherBtn) {
                accent
            } else {
                border
            };
            canvas.fill_rounded_rect(
                search_rect.x as f32,
                search_rect.y as f32,
                search_rect.w as f32,
                search_rect.h as f32,
                radius,
                surface,
            );
            canvas.stroke_rounded_rect(
                search_rect.x as f32,
                search_rect.y as f32,
                search_rect.w as f32,
                search_rect.h as f32,
                radius,
                1.0,
                s_border,
            );
            let kbd_w = (50.0 * s).round() as i32;
            let kbd_h = (search_rect.h - (8.0 * s).round() as i32).max(12);
            let kbd_x = search_rect.x + search_rect.w - kbd_w - (5.0 * s).round() as i32;
            let kbd_y = search_rect.y + (search_rect.h - kbd_h) / 2;
            let kbd_bg = if self.theme.meta.appearance == Appearance::Light {
                Color::rgba(227, 231, 239, 255)
            } else if is_fluent {
                Color::rgba(255, 255, 255, 22)
            } else {
                Color::rgba(32, 37, 50, 255)
            };
            canvas.fill_rounded_rect(
                kbd_x as f32,
                kbd_y as f32,
                kbd_w as f32,
                kbd_h as f32,
                (3.0 * s).clamp(2.0, 5.0),
                kbd_bg,
            );
            canvas.stroke_rounded_rect(
                kbd_x as f32,
                kbd_y as f32,
                kbd_w as f32,
                kbd_h as f32,
                (3.0 * s).clamp(2.0, 5.0),
                1.0,
                border,
            );
            text.draw_text(
                canvas,
                "Sup+Sp",
                kbd_x,
                kbd_y,
                kbd_w,
                kbd_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_size * 0.78).max(8.5),
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Center,
                },
            );
            text.draw_text(
                canvas,
                "Suchen...",
                search_rect.x + (8.0 * s).round() as i32,
                search_rect.y,
                (kbd_x - search_rect.x - (10.0 * s).round() as i32).max(24),
                search_rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_size,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            self.hit_zones.push((search_rect, TaskbarHit::LauncherBtn));
            cursor_x += search_w + gap;
        }

        // Separator before task list
        canvas.fill_rect(cursor_x as f32, (item_y + 4) as f32, 1.0, (item_h - 8).max(6) as f32, border);
        cursor_x += gap + 2;

        // 3. Labeled Task Buttons (Windows Power-User Style!)
        let avail_w = (right_boundary - cursor_x).max(0);
        let count = self.windows.len();
        if count > 0 && avail_w >= 80 {
            let max_btn_w = (195.0 * s).round() as i32;
            let min_btn_w = (96.0 * s).round() as i32;
            let total_gaps = gap * (count.saturating_sub(1) as i32);
            let btn_w = ((avail_w - total_gaps) / count as i32).clamp(min_btn_w, max_btn_w);

            let badge_s = (18.0 * s).round() as i32;
            let badge_r = (3.0 * s).clamp(2.0, 5.0);

            for win in &self.windows {
                if cursor_x + min_btn_w > right_boundary {
                    break;
                }
                let actual_w = btn_w.min(right_boundary - cursor_x);
                let rect = HitRect {
                    x: cursor_x,
                    y: item_y,
                    w: actual_w,
                    h: item_h,
                };
                let is_hover = self.hovered == Some(TaskbarHit::TaskBtn(win.id));

                if win.focused && !win.minimized {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        surface,
                    );
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        1.0,
                        border,
                    );
                } else if is_hover {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        hover_col,
                    );
                }

                // Bottom active / background / minimized indicator bar
                let (ind_w, ind_col) = if win.focused && !win.minimized {
                    ((28.0 * s).round() as i32, accent)
                } else if win.minimized {
                    ((6.0 * s).round() as i32, text_mut)
                } else {
                    ((14.0 * s).round() as i32, text_sec)
                };
                let ind_x = rect.x + (rect.w - ind_w) / 2;
                let ind_h = (2.0 * s).round().max(2.0);
                let ind_y = rect.y + rect.h - (3.0 * s).round() as i32;
                canvas.fill_rounded_rect(ind_x as f32, ind_y as f32, ind_w as f32, ind_h, ind_h * 0.5, ind_col);

                // Mini app badge
                let bx = rect.x + (7.0 * s).round() as i32;
                let by = rect.y + (rect.h - badge_s) / 2;
                let badge_bg = if win.minimized {
                    accent.with_alpha(24)
                } else {
                    accent_soft
                };
                let badge_fg = if win.minimized { text_mut } else { accent };
                canvas.fill_rounded_rect(bx as f32, by as f32, badge_s as f32, badge_s as f32, badge_r, badge_bg);

                let badge_txt = app_badge(&win.app_id, &win.title);
                text.draw_text(
                    canvas,
                    &badge_txt,
                    bx,
                    by,
                    badge_s,
                    badge_s,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_size * 0.78).max(8.5),
                        bold: true,
                        color: badge_fg,
                        align: TextAlign::Center,
                    },
                );

                // Window title label
                let lbl_x = bx + badge_s + (6.0 * s).round() as i32;
                let lbl_w = (rect.x + rect.w - lbl_x - (7.0 * s).round() as i32).max(0);
                let label = if !win.title.is_empty() {
                    win.title.as_str()
                } else if !win.app_id.is_empty() {
                    win.app_id.as_str()
                } else {
                    "Window"
                };
                let lbl_col = if win.focused && !win.minimized {
                    text_pri
                } else if win.minimized {
                    text_mut
                } else {
                    text_sec
                };

                text.draw_text(
                    canvas,
                    label,
                    lbl_x,
                    rect.y,
                    lbl_w,
                    rect.h - 2,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (ui_size * 0.94).max(10.5),
                        bold: win.focused && !win.minimized,
                        color: lbl_col,
                        align: TextAlign::Left,
                    },
                );

                self.hit_zones.push((rect, TaskbarHit::TaskBtn(win.id)));
                cursor_x += actual_w + gap;
            }
        }
    }
}

fn app_badge(app_id: &str, title: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    if lower.contains("foot") || lower.contains("term") || lower.contains("alacritty") || lower.contains("kitty") {
        return ">_".to_string();
    }
    if lower.contains("file") || lower.contains("thunar") || lower.contains("nautilus") {
        return "FS".to_string();
    }
    if lower.contains("task") || lower.contains("btop") {
        return "TM".to_string();
    }
    if lower.contains("firefox") || lower.contains("chrom") {
        return "WB".to_string();
    }
    let src = if !app_id.is_empty() { app_id } else { title };
    let chars: String = src
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .collect();
    if chars.is_empty() {
        "W".to_string()
    } else {
        chars.to_ascii_uppercase()
    }
}
