use std::collections::HashMap;

use vexel_protocol::{
    Appearance, DesktopStateInfo, KeyboardLayoutVisibility, TaskbarConfig, Theme, WindowInfo,
};
use vexel_ui::{ui_layout_scale, Canvas, Color, IconPixmap, TextAlign, TextEngine, TextStyle};

use crate::apps::{app_program, has_dot_suffix, TERMINAL_WRAP};
use crate::system::BatteryStatus;
use crate::tray::TrayItem;

#[derive(Debug, Clone)]
pub struct PinnedAppEntry {
    pub config_key: String,
    pub name: String,
    pub exec: String,
    /// Desktop file id of the resolved app (empty for a bare command).
    pub desktop_id: String,
    pub badge: String,
    pub icon: Option<IconPixmap>,
    pub fill_ratio_milli: u16,
}

impl PinnedAppEntry {
    /// Whether a window with this `app_id` belongs to the pinned app (running indicator,
    /// click focuses the window instead of starting a second instance).
    pub fn owns_window(&self, app_id: &str) -> bool {
        let id = app_id.trim();
        if id.is_empty() {
            return false;
        }
        if id.eq_ignore_ascii_case(&self.config_key) || id.eq_ignore_ascii_case(&self.exec) {
            return true;
        }
        if !self.desktop_id.is_empty()
            && (id.eq_ignore_ascii_case(&self.desktop_id)
                || has_dot_suffix(id, &self.desktop_id)
                || has_dot_suffix(&self.desktop_id, id))
        {
            return true;
        }
        // `Terminal=true` apps run inside a terminal window: that window is the
        // terminal's, and clicking the pin must start the app, not toggle a shell.
        if self.exec.trim_start().starts_with(TERMINAL_WRAP) {
            return false;
        }
        let bin = app_program(&self.exec);
        let tail = id.rsplit('.').next().unwrap_or(id);
        !bin.is_empty() && (id.eq_ignore_ascii_case(bin) || tail.eq_ignore_ascii_case(bin))
    }
}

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

    /// The part between `top` and `bottom` (for rows scrolled halfway out of a list).
    pub fn clip_y(self, top: i32, bottom: i32) -> Option<Self> {
        let y0 = self.y.max(top);
        let y1 = (self.y + self.h).min(bottom);
        (y1 > y0).then_some(Self {
            y: y0,
            h: y1 - y0,
            ..self
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarHit {
    StartBtn,
    LauncherBtn,
    DesktopBtn(u8),
    PinnedBtn(usize),
    TaskBtn(u64),
    OverflowBtn,
    TelemetryBtn,
    TrayBtn(usize),
    /// Opens the list of the tray icons there is no room for.
    TrayOverflowBtn,
    LayoutBtn,
    QuickSettingsBtn,
    ClockBtn,
    ShowDesktop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskbarDragVisual {
    Task(u64),
    Pinned(usize),
    ExternalPin {
        label: String,
        insert_idx: Option<usize>,
    },
}

/// Places for tray icons.
const MAX_TRAY: usize = 10;

pub struct TaskbarState {
    pub theme: Theme,
    pub windows: Vec<WindowInfo>,
    pub desktop_state: DesktopStateInfo,
    pub pinned_apps: Vec<PinnedAppEntry>,
    pub window_icons: HashMap<String, (IconPixmap, u16)>,
    pub tray_items: Vec<TrayItem>,
    pub wm_pss_kib: u64,
    pub shell_pss_kib: u64,
    pub clock_time: String,
    pub clock_date: String,
    pub hovered: Option<TaskbarHit>,
    pub drag_visual: Option<TaskbarDragVisual>,
    pub start_open: bool,
    pub launcher_open: bool,
    pub quick_settings_open: bool,
    pub calendar_open: bool,
    pub volume_pct: u8,
    pub muted: bool,
    pub net_online: bool,
    pub battery: Option<BatteryStatus>,
    pub dnd: bool,
    pub notification_count: usize,
    pub kb_layout_short: String,
    pub kb_layout_count: usize,
    pub is_primary: bool,
    pub config: TaskbarConfig,
    pub hit_zones: Vec<(HitRect, TaskbarHit)>,
    pub pinned_rects: Vec<HitRect>,
    pub pinned_zone: Option<HitRect>,
    pub task_rects: Vec<(u64, HitRect)>,
    pub overflow_windows: Vec<WindowInfo>,
    pub render_scale: f32,
}

impl TaskbarState {
    pub fn new(theme: Theme, clock_time: String, clock_date: String, is_primary: bool) -> Self {
        Self {
            theme,
            windows: Vec::new(),
            desktop_state: DesktopStateInfo {
                active: 1,
                count: 4,
                occupied: Vec::new(),
            },
            pinned_apps: Vec::new(),
            window_icons: HashMap::new(),
            tray_items: Vec::new(),
            wm_pss_kib: 0,
            shell_pss_kib: 0,
            clock_time,
            clock_date,
            hovered: None,
            drag_visual: None,
            start_open: false,
            launcher_open: false,
            quick_settings_open: false,
            calendar_open: false,
            volume_pct: 65,
            muted: false,
            net_online: true,
            battery: None,
            dnd: false,
            notification_count: 0,
            kb_layout_short: "US".to_string(),
            kb_layout_count: 1,
            is_primary,
            config: TaskbarConfig::default(),
            hit_zones: Vec::new(),
            pinned_rects: Vec::new(),
            pinned_zone: None,
            task_rects: Vec::new(),
            overflow_windows: Vec::new(),
            render_scale: 2.0,
        }
    }

    /// How many tray icons are drawn. From one more than there are places for, the last
    /// place goes to the button that lists the others.
    fn tray_shown(&self) -> usize {
        match self.tray_items.len() {
            n @ 0..=MAX_TRAY => n,
            _ => MAX_TRAY - 1,
        }
    }

    /// The tray icons without a place of their own.
    pub fn tray_overflow(&self) -> &[TrayItem] {
        &self.tray_items[self.tray_shown()..]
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

    /// Computes target visible index (`0..self.task_rects.len()`) while dragging a task button.
    pub fn task_drop_index(&self, logical_x: f64) -> Option<usize> {
        if self.task_rects.is_empty() {
            return None;
        }
        let px = logical_x * self.render_scale as f64;
        for (idx, (_, rect)) in self.task_rects.iter().enumerate() {
            let mid = rect.x as f64 + rect.w as f64 * 0.5;
            if px < mid {
                return Some(idx);
            }
        }
        Some(self.task_rects.len() - 1)
    }

    /// Computes insertion slot (`0..=self.pinned_rects.len()`) for pinned apps at `logical_x`.
    pub fn pinned_insert_index(&self, logical_x: f64) -> usize {
        if self.pinned_rects.is_empty() {
            return 0;
        }
        let px = logical_x * self.render_scale as f64;
        for (idx, rect) in self.pinned_rects.iter().enumerate() {
            let mid = rect.x as f64 + rect.w as f64 * 0.5;
            if px < mid {
                return idx;
            }
        }
        self.pinned_rects.len()
    }

    /// Computes target reorder index (`0..self.pinned_rects.len()`) while dragging an existing pinned icon.
    pub fn pinned_reorder_index(&self, logical_x: f64) -> Option<usize> {
        if self.pinned_rects.is_empty() {
            return None;
        }
        let px = logical_x * self.render_scale as f64;
        for (idx, rect) in self.pinned_rects.iter().enumerate() {
            let mid = rect.x as f64 + rect.w as f64 * 0.5;
            if px < mid {
                return Some(idx);
            }
        }
        Some(self.pinned_rects.len() - 1)
    }

    /// Tests whether a Start Menu drag pointer `(logical_x, logical_y)` in taskbar-local coordinates
    /// is hovering the pinned apps drop zone and returns the insertion index (`0..=pinned_apps.len()`).
    pub fn hit_pinned_drop_zone(
        &self,
        logical_x: f64,
        logical_y: f64,
        bar_h_logical: u32,
    ) -> Option<usize> {
        if logical_y < -12.0 || logical_y > bar_h_logical as f64 + 16.0 {
            return None;
        }
        let zone = self.pinned_zone?;
        let s = self.render_scale as f64;
        let px = logical_x * s;
        let left = zone.x as f64 - 24.0 * s;
        let right = (zone.x + zone.w) as f64 + 72.0 * s;
        if px >= left && px <= right {
            Some(self.pinned_insert_index(logical_x))
        } else {
            None
        }
    }

    pub fn render(&mut self, canvas: &mut Canvas, text: &mut TextEngine, buf_scale: f32) {
        self.hit_zones.clear();
        self.pinned_rects.clear();
        self.pinned_zone = None;
        self.task_rects.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = ui_layout_scale(buf_scale);

        let is_fluent = self.theme.effects.blur_radius > 0;
        let bg_raw = Color::from_hex_or(&self.theme.colors.taskbar, Color::rgba(17, 19, 25, 255));
        let bg = if is_fluent {
            bg_raw.with_alpha(202)
        } else {
            bg_raw
        };
        let surface_raw =
            Color::from_hex_or(&self.theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let surface = if is_fluent {
            surface_raw.with_alpha(188)
        } else {
            surface_raw
        };
        let border = if is_fluent {
            Color::rgba(158, 184, 236, 54)
        } else {
            Color::from_hex_or(&self.theme.colors.border, Color::rgba(40, 45, 59, 255))
        };
        let accent = Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let text_pri = Color::from_hex_or(&self.theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &self.theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(
            &self.theme.colors.text_muted,
            Color::rgba(96, 105, 125, 255),
        );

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
        let mut right_cursor_x = if self.config.show_desktop_sliver {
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
            canvas.fill_rect(
                sliver_rect.x as f32,
                4.0,
                1.0,
                (h - 8).max(4) as f32,
                border,
            );
            self.hit_zones.push((sliver_rect, TaskbarHit::ShowDesktop));
            sliver_rect.x - gap
        } else {
            w - pad_x
        };

        // Clock (single-line "YYYY-MM-DD · HH:MM") — clickable pill opening the Calendar Popup!
        let clock_size = (mono_size * 0.96).max(10.0);
        let date_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: clock_size,
            bold: false,
            color: if self.calendar_open { accent } else { text_sec },
            align: TextAlign::Left,
        };
        let sep_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: clock_size,
            bold: false,
            color: if self.calendar_open {
                accent.with_alpha(180)
            } else {
                text_mut
            },
            align: TextAlign::Left,
        };
        let time_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: clock_size,
            bold: true,
            color: if self.calendar_open { accent } else { text_pri },
            align: TextAlign::Left,
        };
        let clock_sep = " · ";
        let has_date = self.config.show_date && !self.clock_date.is_empty();
        let date_wf = if has_date {
            text.measure_width(&self.clock_date, date_style)
        } else {
            0.0
        };
        let sep_wf = if has_date {
            text.measure_width(clock_sep, sep_style)
        } else {
            0.0
        };
        let time_wf = text.measure_width(&self.clock_time, time_style);
        let clock_content_w = (date_wf + sep_wf + time_wf).ceil() as i32;
        let clock_pad = (9.0 * s).round() as i32;
        let clock_w = clock_content_w + clock_pad * 2;
        let clock_x = right_cursor_x - clock_w;
        let clock_rect = HitRect {
            x: clock_x,
            y: item_y,
            w: clock_w,
            h: item_h,
        };
        if self.calendar_open {
            canvas.fill_rounded_rect(
                clock_rect.x as f32,
                clock_rect.y as f32,
                clock_rect.w as f32,
                clock_rect.h as f32,
                radius,
                accent_soft,
            );
            canvas.stroke_rounded_rect(
                clock_rect.x as f32,
                clock_rect.y as f32,
                clock_rect.w as f32,
                clock_rect.h as f32,
                radius,
                (1.0 * s).max(1.0),
                accent,
            );
        } else if self.hovered == Some(TaskbarHit::ClockBtn) {
            canvas.fill_rounded_rect(
                clock_rect.x as f32,
                clock_rect.y as f32,
                clock_rect.w as f32,
                clock_rect.h as f32,
                radius,
                hover_col,
            );
        }
        let content_x = clock_rect.x + (clock_rect.w - clock_content_w) / 2;
        if has_date {
            text.draw_text(
                canvas,
                &self.clock_date,
                content_x,
                clock_rect.y,
                date_wf.ceil() as i32 + 4,
                clock_rect.h,
                date_style,
            );
            text.draw_text(
                canvas,
                clock_sep,
                content_x + date_wf.round() as i32,
                clock_rect.y,
                sep_wf.ceil() as i32 + 4,
                clock_rect.h,
                sep_style,
            );
        }
        text.draw_text(
            canvas,
            &self.clock_time,
            content_x + (date_wf + sep_wf).round() as i32,
            clock_rect.y,
            time_wf.ceil() as i32 + 4,
            clock_rect.h,
            time_style,
        );
        self.hit_zones.push((clock_rect, TaskbarHit::ClockBtn));

        let sep_r_x = clock_x - gap;
        canvas.fill_rect(
            sep_r_x as f32,
            (item_y + 4) as f32,
            1.0,
            (item_h - 8).max(6) as f32,
            border,
        );
        right_cursor_x = sep_r_x - gap;

        // Keyboard layout pill (DE / US — click cycles XKB layout live!)
        let show_kb_layout = match self.config.show_keyboard_layout {
            KeyboardLayoutVisibility::Auto => self.kb_layout_count > 1,
            KeyboardLayoutVisibility::Always => true,
            KeyboardLayoutVisibility::Never => false,
        };
        if show_kb_layout {
            let kb_w = (32.0 * s).round() as i32;
            let kb_rect = HitRect {
                x: right_cursor_x - kb_w,
                y: item_y,
                w: kb_w,
                h: item_h,
            };
            if self.hovered == Some(TaskbarHit::LayoutBtn) {
                canvas.fill_rounded_rect(
                    kb_rect.x as f32,
                    kb_rect.y as f32,
                    kb_rect.w as f32,
                    kb_rect.h as f32,
                    radius,
                    hover_col,
                );
            }
            text.draw_text(
                canvas,
                &self.kb_layout_short,
                kb_rect.x,
                kb_rect.y,
                kb_rect.w,
                kb_rect.h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_size * 0.94).max(9.5),
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((kb_rect, TaskbarHit::LayoutBtn));
            right_cursor_x = kb_rect.x - gap;
        }

        // Quick Settings Cluster Pill (Audio · Network · [Battery] · [DND] / Notification Badge)
        let vol_lbl = if self.muted {
            "MUTE".to_string()
        } else {
            format!("VOL {}%", self.volume_pct)
        };
        let net_lbl = if self.net_online { "NET" } else { "OFF" };
        let mut qs_parts = vec![vol_lbl, net_lbl.to_string()];
        let mut low_battery = false;
        if let Some(ref bat) = self.battery {
            let tag = if bat.charging {
                format!("CHG {}%", bat.percent)
            } else {
                format!("BAT {}%", bat.percent)
            };
            if !bat.charging && bat.percent <= 20 {
                low_battery = true;
            }
            qs_parts.push(tag);
        }
        if self.dnd {
            qs_parts.push("DND".to_string());
        }
        let qs_txt = qs_parts.join("  ·  ");
        let err_col = Color::from_hex_or(&self.theme.colors.err, Color::rgba(229, 91, 105, 255));
        let qs_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: (small_size * 0.94).max(9.5),
            bold: self.quick_settings_open || low_battery,
            color: if self.quick_settings_open {
                accent
            } else if low_battery {
                err_col
            } else {
                text_pri
            },
            align: TextAlign::Left,
        };
        let badge_extra = if self.notification_count > 0 {
            (24.0 * s).round() as i32
        } else {
            0
        };
        let qs_txt_w = text.measure_width(&qs_txt, qs_style).ceil() as i32;
        let qs_w =
            (qs_txt_w + (18.0 * s).round() as i32 + badge_extra).max((88.0 * s).round() as i32);
        let qs_rect = HitRect {
            x: right_cursor_x - qs_w,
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
        if self.is_primary && !self.tray_items.is_empty() {
            let tray_btn_s = ((24.0 * s).round() as i32).clamp(20, item_h);
            let tray_icon_target = ((16.0 * s).round() as i32).clamp(12, (tray_btn_s - 4).max(12));
            let tray_badge_s = ((18.0 * s).round() as i32).clamp(14, (tray_btn_s - 2).max(14));
            let tray_y = item_y + (item_h - tray_btn_s) / 2;
            let tray_gap = (2.0 * s).round() as i32;
            let err_col =
                Color::from_hex_or(&self.theme.colors.err, Color::rgba(229, 91, 105, 255));
            let attention_dot = |canvas: &mut Canvas, rect: HitRect| {
                let dot = (5.0 * s).round();
                canvas.fill_rounded_rect(
                    (rect.x + rect.w) as f32 - dot - (2.0 * s),
                    rect.y as f32 + (2.0 * s),
                    dot,
                    dot,
                    dot * 0.5,
                    err_col,
                );
            };

            let overflow = self.tray_overflow();
            if !overflow.is_empty() {
                let rect = HitRect {
                    x: next_right_x - tray_btn_s,
                    y: tray_y,
                    w: tray_btn_s,
                    h: tray_btn_s,
                };
                if self.hovered == Some(TaskbarHit::TrayOverflowBtn) {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        hover_col,
                    );
                }
                text.draw_text(
                    canvas,
                    &format!("+{}", overflow.len()),
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_size * 0.92).max(9.5),
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
                if overflow.iter().any(|item| item.needs_attention) {
                    attention_dot(canvas, rect);
                }
                self.hit_zones.push((rect, TaskbarHit::TrayOverflowBtn));
                next_right_x = rect.x - tray_gap;
            }

            for idx in (0..self.tray_shown()).rev() {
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
                    let dst = fit_tray_icon_rect(
                        rect,
                        pix.width,
                        pix.height,
                        item.fill_ratio_milli as f32 * 0.001,
                        tray_icon_target,
                    );
                    canvas.draw_rgba_scaled_smooth(
                        &pix.rgba, pix.width, pix.height, dst.x, dst.y, dst.w, dst.h,
                    );
                } else {
                    let bx = rect.x + (rect.w - tray_badge_s) / 2;
                    let by = rect.y + (rect.h - tray_badge_s) / 2;
                    canvas.fill_rounded_rect(
                        bx as f32,
                        by as f32,
                        tray_badge_s as f32,
                        tray_badge_s as f32,
                        (4.0 * s).clamp(2.0, 5.0),
                        surface,
                    );
                    let lbl = item.short_label();
                    text.draw_text(
                        canvas,
                        &lbl,
                        bx,
                        by,
                        tray_badge_s,
                        tray_badge_s,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_size * 0.76).max(8.5),
                            bold: true,
                            color: text_pri,
                            align: TextAlign::Center,
                        },
                    );
                }
                if item.needs_attention {
                    attention_dot(canvas, rect);
                }
                self.hit_zones.push((rect, TaskbarHit::TrayBtn(idx)));
                next_right_x = tx - tray_gap;
            }
            next_right_x -= (2.0 * s).round() as i32;
        }

        // Live PSS Telemetry pill ("DE 36M  WM 26M  SH 10M") — only format/measure when enabled!
        let right_boundary =
            if self.is_primary && self.config.show_telemetry && w > (760.0 * s) as i32 {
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
                let tele_w = (text.measure_width(&telemetry_txt, tele_style).ceil() as i32
                    + (14.0 * s) as i32)
                    .max(90);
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
        canvas.fill_rect(
            gx + g_cell + g_gap,
            gy + g_cell + g_gap,
            g_cell,
            g_cell,
            accent,
        );

        let start_lbl_x = (gx + g_total + 7.0 * s).round() as i32;
        let start_lbl = vexel_i18n::t("shell.start");
        text.draw_text(
            canvas,
            &start_lbl,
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
        let search_lbl = vexel_i18n::t("shell.search_placeholder");
        let search_lbl_style = TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: small_size,
            bold: false,
            color: text_mut,
            align: TextAlign::Left,
        };
        let kbd_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: (small_size * 0.78).max(8.5),
            bold: false,
            color: text_sec,
            align: TextAlign::Center,
        };
        const SEARCH_HINT: &str = "Super+Space";
        let lbl_w = text.measure_width(&search_lbl, search_lbl_style).ceil() as i32;
        let hint_w = text.measure_width(SEARCH_HINT, kbd_style).ceil() as i32;
        let (search_w, kbd_w) = search_pill_layout(lbl_w, hint_w, s);
        if self.config.show_search && cursor_x + search_w + 120 < right_boundary {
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
            let kbd_h = (search_rect.h - (8.0 * s).round() as i32).max(12);
            let kbd_x = search_rect.x + search_rect.w - kbd_w - (5.0 * s).round() as i32;
            let kbd_y = search_rect.y + (search_rect.h - kbd_h) / 2;
            if kbd_w > 0 {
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
                text.draw_text(canvas, SEARCH_HINT, kbd_x, kbd_y, kbd_w, kbd_h, kbd_style);
            }
            let lbl_right = if kbd_w > 0 {
                kbd_x
            } else {
                search_rect.x + search_rect.w
            };
            text.draw_text_ellipsized(
                canvas,
                &search_lbl,
                search_rect.x + (8.0 * s).round() as i32,
                search_rect.y,
                (lbl_right - search_rect.x - (10.0 * s).round() as i32).max(24),
                search_rect.h,
                search_lbl_style,
            );
            self.hit_zones.push((search_rect, TaskbarHit::LauncherBtn));
            cursor_x += search_w + gap;
        }

        // 2a. Virtual Desktop Switcher Pills (1..=desktop_count)
        // Only when `taskbar { show-desktops true }`: with the switch off there are no
        // pills, no hit zones and no reserved width (desktop shortcuts keep working).
        let desk_count = self.desktop_state.count.clamp(1, 9);
        if self.config.show_desktops && desk_count > 1 {
            let pill_w = (22.0 * s).round() as i32;
            let pill_gap = (3.0 * s).round() as i32;
            let total_desk_w = (desk_count as i32) * pill_w + ((desk_count as i32) - 1) * pill_gap;
            if cursor_x + total_desk_w + 80 < right_boundary {
                for d in 1..=desk_count {
                    let rect = HitRect {
                        x: cursor_x,
                        y: item_y + 2,
                        w: pill_w,
                        h: (item_h - 4).max(16),
                    };
                    let is_active = d == self.desktop_state.active;
                    let is_hovered = self.hovered == Some(TaskbarHit::DesktopBtn(d));
                    let is_occupied = self.desktop_state.occupied.contains(&d);

                    if is_active {
                        canvas.fill_rounded_rect(
                            rect.x as f32,
                            rect.y as f32,
                            rect.w as f32,
                            rect.h as f32,
                            (4.0 * s).clamp(3.0, 7.0),
                            accent_soft,
                        );
                        canvas.stroke_rounded_rect(
                            rect.x as f32,
                            rect.y as f32,
                            rect.w as f32,
                            rect.h as f32,
                            (4.0 * s).clamp(3.0, 7.0),
                            1.0,
                            accent,
                        );
                    } else if is_hovered {
                        canvas.fill_rounded_rect(
                            rect.x as f32,
                            rect.y as f32,
                            rect.w as f32,
                            rect.h as f32,
                            (4.0 * s).clamp(3.0, 7.0),
                            hover_col,
                        );
                    }

                    let lbl = d.to_string();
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
                            size: (small_size * 0.90).max(9.0),
                            bold: is_active,
                            color: if is_active {
                                text_pri
                            } else if is_occupied {
                                text_sec
                            } else {
                                text_mut
                            },
                            align: TextAlign::Center,
                        },
                    );

                    if is_occupied && !is_active {
                        let dot_w = (4.0 * s).round().max(3.0);
                        let dot_h = (2.0 * s).round().max(2.0);
                        canvas.fill_rect(
                            rect.x as f32 + (rect.w as f32 - dot_w) * 0.5,
                            (rect.y + rect.h) as f32 - dot_h - 1.0,
                            dot_w,
                            dot_h,
                            accent.with_alpha(180),
                        );
                    }

                    self.hit_zones.push((rect, TaskbarHit::DesktopBtn(d)));
                    cursor_x += pill_w + pill_gap;
                }
                // Subtle separator after desktop switcher
                let sep_h = (item_h - (10.0 * s).round() as i32).max(10);
                canvas.fill_rect(
                    (cursor_x + (2.0 * s).round() as i32) as f32,
                    (item_y + (item_h - sep_h) / 2) as f32,
                    s.max(1.0),
                    sep_h as f32,
                    border,
                );
                cursor_x += (7.0 * s).round() as i32;
            }
        }

        // 2b. Pinned Quick-Launch Apps (configurable via vexel.kdl `pinned { app "..."; }`)
        let ext_pin_preview = match &self.drag_visual {
            Some(TaskbarDragVisual::ExternalPin { label, insert_idx }) => {
                Some((label.clone(), *insert_idx))
            }
            _ => None,
        };
        let pin_btn_s = ((28.0 * s).round() as i32).clamp(22, item_h);
        let pin_y = item_y + (item_h - pin_btn_s) / 2;
        let pin_icon_target = ((18.0 * s).round() as i32).clamp(14, (pin_btn_s - 4).max(14));
        let pin_gap = (3.0 * s).round() as i32;
        let pinned_start_x = cursor_x;

        if !self.pinned_apps.is_empty() && cursor_x + ((36.0 * s) as i32) < right_boundary {
            for (p_idx, pin) in self.pinned_apps.iter().enumerate() {
                if cursor_x + pin_btn_s + 80 > right_boundary {
                    break;
                }
                let rect = HitRect {
                    x: cursor_x,
                    y: pin_y,
                    w: pin_btn_s,
                    h: pin_btn_s,
                };
                let is_dragged_pin = matches!(self.drag_visual, Some(TaskbarDragVisual::Pinned(idx)) if idx == p_idx);
                let is_hov = self.hovered == Some(TaskbarHit::PinnedBtn(p_idx));
                if is_dragged_pin {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        accent_soft,
                    );
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        (1.5 * s).max(1.0),
                        accent,
                    );
                } else if is_hov {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        hover_col,
                    );
                }
                if let Some(ref pix) = pin.icon {
                    let dst = fit_tray_icon_rect(
                        rect,
                        pix.width,
                        pix.height,
                        pin.fill_ratio_milli as f32 * 0.001,
                        pin_icon_target,
                    );
                    canvas.draw_rgba_scaled_smooth(
                        &pix.rgba, pix.width, pix.height, dst.x, dst.y, dst.w, dst.h,
                    );
                } else {
                    let b_sz = ((20.0 * s).round() as i32).clamp(14, pin_btn_s - 2);
                    let bx = rect.x + (rect.w - b_sz) / 2;
                    let by = rect.y + (rect.h - b_sz) / 2;
                    canvas.fill_rounded_rect(
                        bx as f32,
                        by as f32,
                        b_sz as f32,
                        b_sz as f32,
                        (4.0 * s).clamp(2.0, 5.0),
                        accent_soft,
                    );
                    text.draw_text(
                        canvas,
                        &pin.badge,
                        bx,
                        by,
                        b_sz,
                        b_sz,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_size * 0.78).max(8.5),
                            bold: true,
                            color: accent,
                            align: TextAlign::Center,
                        },
                    );
                }
                let is_running = self.windows.iter().any(|w| pin.owns_window(&w.app_id));
                if is_running {
                    let dot_w = (8.0 * s).round().max(4.0);
                    let dot_h = (2.5 * s).round().max(2.0);
                    canvas.fill_rounded_rect(
                        rect.x as f32 + (rect.w as f32 - dot_w) * 0.5,
                        (rect.y + rect.h) as f32 - dot_h - 1.0,
                        dot_w,
                        dot_h,
                        dot_h * 0.5,
                        accent,
                    );
                }
                self.pinned_rects.push(rect);
                self.hit_zones.push((rect, TaskbarHit::PinnedBtn(p_idx)));
                cursor_x += pin_btn_s + pin_gap;
            }
            cursor_x += (2.0 * s).round() as i32;
        }

        // External Start-Menu → Taskbar pin drop zone & insertion indicator
        if let Some((ref drag_lbl, insert_idx)) = ext_pin_preview {
            let zone_rect = if self.pinned_rects.is_empty() {
                let pill_w = (68.0 * s).round() as i32;
                let pill = HitRect {
                    x: pinned_start_x,
                    y: pin_y,
                    w: pill_w.min((right_boundary - pinned_start_x - 24).max(32)),
                    h: pin_btn_s,
                };
                cursor_x = pill.x + pill.w + (4.0 * s).round() as i32;
                pill
            } else {
                let first_x = self
                    .pinned_rects
                    .first()
                    .map(|r| r.x)
                    .unwrap_or(pinned_start_x);
                let last_r = self
                    .pinned_rects
                    .last()
                    .map(|r| r.x + r.w)
                    .unwrap_or(pinned_start_x + pin_btn_s);
                HitRect {
                    x: (first_x - (3.0 * s).round() as i32).max(0),
                    y: pin_y,
                    w: (last_r - first_x + (6.0 * s).round() as i32).max(pin_btn_s),
                    h: pin_btn_s,
                }
            };
            self.pinned_zone = Some(zone_rect);

            let is_armed = insert_idx.is_some();
            canvas.fill_rounded_rect(
                zone_rect.x as f32,
                zone_rect.y as f32,
                zone_rect.w as f32,
                zone_rect.h as f32,
                radius,
                if is_armed {
                    accent.with_alpha(52)
                } else {
                    accent.with_alpha(24)
                },
            );
            canvas.stroke_rounded_rect(
                zone_rect.x as f32,
                zone_rect.y as f32,
                zone_rect.w as f32,
                zone_rect.h as f32,
                radius,
                (1.5 * s).max(1.0),
                if is_armed {
                    accent
                } else {
                    accent.with_alpha(150)
                },
            );

            if self.pinned_rects.is_empty() {
                let hint = if is_armed {
                    format!("+ {}", drag_lbl)
                } else {
                    "+ Pin".to_string()
                };
                text.draw_text_ellipsized(
                    canvas,
                    &hint,
                    zone_rect.x + (4.0 * s).round() as i32,
                    zone_rect.y,
                    (zone_rect.w - (8.0 * s).round() as i32).max(12),
                    zone_rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_size * 0.90).max(9.0),
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
            } else if let Some(ins) = insert_idx {
                let bar_w = (3.0 * s).round().max(2.0);
                let line_x = if ins == 0 {
                    self.pinned_rects[0].x as f32 - bar_w * 0.5 - (1.5 * s)
                } else if ins >= self.pinned_rects.len() {
                    let last = self.pinned_rects[self.pinned_rects.len() - 1];
                    (last.x + last.w) as f32 + (1.5 * s) - bar_w * 0.5
                } else {
                    let prev = self.pinned_rects[ins - 1];
                    let next = self.pinned_rects[ins];
                    ((prev.x + prev.w + next.x) as f32) * 0.5 - bar_w * 0.5
                };
                canvas.fill_rounded_rect(
                    line_x,
                    (pin_y + (2.0 * s).round() as i32) as f32,
                    bar_w,
                    (pin_btn_s - (4.0 * s).round() as i32).max(8) as f32,
                    bar_w * 0.5,
                    accent,
                );
            }
        } else {
            self.pinned_zone = Some(if self.pinned_rects.is_empty() {
                HitRect {
                    x: pinned_start_x,
                    y: pin_y,
                    w: pin_btn_s,
                    h: pin_btn_s,
                }
            } else {
                let first_x = self.pinned_rects[0].x;
                let last_r = self.pinned_rects[self.pinned_rects.len() - 1].x
                    + self.pinned_rects[self.pinned_rects.len() - 1].w;
                HitRect {
                    x: first_x,
                    y: pin_y,
                    w: (last_r - first_x).max(pin_btn_s),
                    h: pin_btn_s,
                }
            });
        }

        // Separator before task list
        canvas.fill_rect(
            cursor_x as f32,
            (item_y + 4) as f32,
            1.0,
            (item_h - 8).max(6) as f32,
            border,
        );
        cursor_x += gap + 2;

        // 3. Labeled Task Buttons (Windows Power-User Style + `+N` Overflow Pill!)
        self.overflow_windows.clear();
        let avail_w = (right_boundary - cursor_x).max(0);
        let count = self.windows.len();
        if count > 0 && avail_w >= (44.0 * s).round() as i32 {
            let max_btn_w = (195.0 * s).round() as i32;
            let min_btn_w = (96.0 * s).round() as i32;
            let overflow_pill_w = (38.0 * s).round() as i32;
            let total_min_needed =
                (count as i32) * min_btn_w + gap * (count.saturating_sub(1) as i32);
            let task_limit_x = if total_min_needed > avail_w {
                (right_boundary - overflow_pill_w - gap).max(cursor_x)
            } else {
                right_boundary
            };
            let task_avail_w = (task_limit_x - cursor_x).max(0);
            let max_fit = if task_avail_w < min_btn_w {
                0
            } else {
                ((task_avail_w + gap) / (min_btn_w + gap)) as usize
            };
            let shown_count = count.min(max_fit);
            let total_gaps = gap * (shown_count.saturating_sub(1) as i32);
            let btn_w = ((task_avail_w - total_gaps) / shown_count.max(1) as i32)
                .clamp(min_btn_w, max_btn_w);

            let badge_s = (18.0 * s).round() as i32;
            let badge_r = (3.0 * s).clamp(2.0, 5.0);

            for (idx, win) in self.windows.iter().enumerate() {
                if idx >= shown_count || cursor_x + min_btn_w > task_limit_x {
                    self.overflow_windows.push(win.clone());
                    continue;
                }
                let actual_w = btn_w.min(task_limit_x - cursor_x);
                let rect = HitRect {
                    x: cursor_x,
                    y: item_y,
                    w: actual_w,
                    h: item_h,
                };
                let is_hover = self.hovered == Some(TaskbarHit::TaskBtn(win.id));
                let is_dragged_task =
                    matches!(self.drag_visual, Some(TaskbarDragVisual::Task(id)) if id == win.id);

                if is_dragged_task {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        accent_soft,
                    );
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        radius,
                        (1.5 * s).max(1.0),
                        accent,
                    );
                } else if win.focused && !win.minimized {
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
                canvas.fill_rounded_rect(
                    ind_x as f32,
                    ind_y as f32,
                    ind_w as f32,
                    ind_h,
                    ind_h * 0.5,
                    ind_col,
                );

                // Mini app icon (real Freedesktop PNG/SVG if available, else crisp badge fallback)
                let bx = rect.x + (7.0 * s).round() as i32;
                let by = rect.y + (rect.h - badge_s) / 2;
                let app_key = win.app_id.to_ascii_lowercase();
                if let Some((pix, ratio_milli)) = self.window_icons.get(&app_key) {
                    let slot = HitRect {
                        x: bx,
                        y: by,
                        w: badge_s,
                        h: badge_s,
                    };
                    let dst = fit_tray_icon_rect(
                        slot,
                        pix.width,
                        pix.height,
                        *ratio_milli as f32 * 0.001,
                        ((16.0 * s).round() as i32).clamp(12, badge_s),
                    );
                    canvas.draw_rgba_scaled_smooth(
                        &pix.rgba, pix.width, pix.height, dst.x, dst.y, dst.w, dst.h,
                    );
                } else {
                    let badge_bg = if win.minimized {
                        accent.with_alpha(24)
                    } else {
                        accent_soft
                    };
                    let badge_fg = if win.minimized { text_mut } else { accent };
                    canvas.fill_rounded_rect(
                        bx as f32,
                        by as f32,
                        badge_s as f32,
                        badge_s as f32,
                        badge_r,
                        badge_bg,
                    );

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
                }

                // Window title label
                let lbl_x = bx + badge_s + (6.0 * s).round() as i32;
                let lbl_w = (rect.x + rect.w - lbl_x - (7.0 * s).round() as i32).max(0);
                let fallback_win = vexel_i18n::t("shell.window_fallback");
                let label = if !win.title.is_empty() {
                    win.title.as_str()
                } else if !win.app_id.is_empty() {
                    win.app_id.as_str()
                } else {
                    fallback_win.as_str()
                };
                let lbl_col = if win.focused && !win.minimized {
                    text_pri
                } else if win.minimized {
                    text_mut
                } else {
                    text_sec
                };
                let lbl_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: (ui_size * 0.94).max(10.5),
                    bold: win.focused && !win.minimized,
                    color: lbl_col,
                    align: TextAlign::Left,
                };
                // Display only: when the title doesn't fit, drop the shared "VEXEL " brand
                // prefix so "VEXEL Settings" / "VEXEL Store" stay distinguishable.
                let label = match short_vexel_title(label) {
                    Some(short) if text.measure_width(label, lbl_style).ceil() as i32 > lbl_w => {
                        short
                    }
                    _ => label,
                };

                text.draw_text_ellipsized(
                    canvas,
                    label,
                    lbl_x,
                    rect.y,
                    lbl_w,
                    rect.h - 2,
                    lbl_style,
                );

                self.task_rects.push((win.id, rect));
                self.hit_zones.push((rect, TaskbarHit::TaskBtn(win.id)));
                cursor_x += actual_w + gap;
            }

            if !self.overflow_windows.is_empty() && cursor_x + (32.0 * s) as i32 <= right_boundary {
                let ov_w = (36.0 * s).round() as i32;
                let ov_rect = HitRect {
                    x: cursor_x,
                    y: item_y,
                    w: ov_w.min(right_boundary - cursor_x),
                    h: item_h,
                };
                let is_hov = self.hovered == Some(TaskbarHit::OverflowBtn);
                canvas.fill_rounded_rect(
                    ov_rect.x as f32,
                    ov_rect.y as f32,
                    ov_rect.w as f32,
                    ov_rect.h as f32,
                    radius,
                    if is_hov { accent_soft } else { surface },
                );
                canvas.stroke_rounded_rect(
                    ov_rect.x as f32,
                    ov_rect.y as f32,
                    ov_rect.w as f32,
                    ov_rect.h as f32,
                    radius,
                    1.0,
                    if is_hov { accent } else { border },
                );
                let ov_lbl = format!("+{}", self.overflow_windows.len());
                text.draw_text(
                    canvas,
                    &ov_lbl,
                    ov_rect.x,
                    ov_rect.y,
                    ov_rect.w,
                    ov_rect.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_size * 0.92).max(9.5),
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((ov_rect, TaskbarHit::OverflowBtn));
            }
        }

        // A click right at the edge of the screen counts for the button next to it: the
        // pointer stops there, so nothing is easier to hit.
        for (rect, hit) in &mut self.hit_zones {
            rect.h = h + 1 - rect.y;
            if *hit == TaskbarHit::StartBtn {
                rect.w += rect.x;
                rect.x = 0;
            }
        }
    }
}

fn app_badge(app_id: &str, title: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    if lower.contains("foot")
        || lower.contains("term")
        || lower.contains("alacritty")
        || lower.contains("kitty")
    {
        return ">_".to_string();
    }
    if lower.contains("file") || lower.contains("thunar") || lower.contains("nautilus") {
        return "FS".to_string();
    }
    if lower.contains("task") || lower.contains("btop") {
        return "TM".to_string();
    }
    if lower.contains("disk") || lower.contains("baobab") {
        return "DK".to_string();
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

/// Computes an aspect-preserving, optically balanced destination rect inside `container`
/// for a normalized tray icon pixmap. Heavy full-bleed square/circular icons receive a
/// subtle optical weight reduction so they visually match lighter symbolic glyphs.
/// `"VEXEL Settings"` → `Some("Settings")`; `None` if there is no brand prefix to drop.
fn short_vexel_title(title: &str) -> Option<&str> {
    let rest = title.strip_prefix("VEXEL ")?.trim_start();
    (!rest.is_empty()).then_some(rest)
}

/// Width of the taskbar search pill and of its shortcut keycap (`0` = hint hidden).
///
/// The pill grows from 146 to at most 176 logical px so label + "Super+Space" both fit
/// unclipped; if they still don't (long translation / big font), the keycap is dropped.
fn search_pill_layout(label_w: i32, hint_w: i32, s: f32) -> (i32, i32) {
    let px = |v: f32| (v * s).round() as i32;
    let base_w = px(146.0);
    let max_w = px(176.0);
    let kbd_w = hint_w + px(12.0);
    // left pad + label + gap + keycap + right pad
    let needed = px(8.0) + label_w + px(8.0) + kbd_w + px(5.0);
    if needed <= max_w {
        (base_w.max(needed), kbd_w)
    } else {
        (base_w, 0)
    }
}

fn fit_tray_icon_rect(
    container: HitRect,
    pix_w: u32,
    pix_h: u32,
    fill_ratio: f32,
    target_px: i32,
) -> HitRect {
    let target = target_px.max(1) as f32;
    let pw = pix_w.max(1) as f32;
    let ph = pix_h.max(1) as f32;
    let aspect_ratio = pw.min(ph) / pw.max(ph);

    let optical_scale = if aspect_ratio >= 0.75 && fill_ratio > 0.60 {
        let t = ((fill_ratio - 0.60) / 0.25).clamp(0.0, 1.0);
        1.0 - t * 0.12
    } else {
        1.0
    };
    let max_side = (target * optical_scale).max(8.0);
    let scale = (max_side / pw).min(max_side / ph);
    let dst_w = (pw * scale).round().max(1.0) as i32;
    let dst_h = (ph * scale).round().max(1.0) as i32;
    HitRect {
        x: container.x + (container.w - dst_w) / 2,
        y: container.y + (container.h - dst_h) / 2,
        w: dst_w,
        h: dst_h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_app_claims_only_its_own_windows() {
        let pin = |key: &str, exec: &str, desktop_id: &str| PinnedAppEntry {
            config_key: key.into(),
            name: String::new(),
            exec: exec.into(),
            desktop_id: desktop_id.into(),
            badge: String::new(),
            icon: None,
            fill_ratio_milli: 0,
        };
        let term = pin("vexel-term", "vexel-term", "vexel-term");
        assert!(term.owns_window("vexel-term"));
        assert!(!term.owns_window("firefox"));
        assert!(!term.owns_window(""));

        // A terminal app's window is the terminal's: the pin never claims it, so a click
        // launches the app instead of minimizing an unrelated shell.
        let htop = pin("vexel-term -e htop", "vexel-term -e htop", "htop");
        assert!(!htop.owns_window("vexel-term"));

        // Flatpak: the program is `flatpak`, the window reports the app id.
        let signal = pin(
            "flatpak run org.signal.Signal",
            "flatpak run org.signal.Signal",
            "org.signal.Signal",
        );
        assert!(signal.owns_window("org.signal.Signal"));
        assert!(!signal.owns_window("com.discordapp.Discord"));

        // Short vs. reverse-DNS ids, and a program with arguments.
        let files = pin(
            "org.gnome.Nautilus",
            "nautilus --new-window",
            "org.gnome.Nautilus",
        );
        assert!(files.owns_window("org.gnome.Nautilus"));
        assert!(files.owns_window("nautilus"));
        let firefox = pin("firefox", "/usr/bin/firefox", "firefox");
        assert!(firefox.owns_window("org.mozilla.firefox"));
        assert!(firefox.owns_window("Firefox"));
    }

    #[test]
    fn short_vexel_title_drops_brand_prefix_only() {
        assert_eq!(short_vexel_title("VEXEL Settings"), Some("Settings"));
        assert_eq!(short_vexel_title("VEXEL Store"), Some("Store"));
        assert_eq!(short_vexel_title("VEXEL "), None);
        assert_eq!(short_vexel_title("Firefox"), None);
        assert_eq!(short_vexel_title("VEXELFoo"), None);
    }

    #[test]
    fn search_pill_shows_full_hint_or_none() {
        // Fits: pill widens as needed, keycap keeps its measured width.
        let (w, kbd) = search_pill_layout(50, 60, 1.0);
        assert_eq!(kbd, 72);
        assert!((8 + 50 + 8 + 72 + 5..=176).contains(&w));
        // Short label: base width.
        assert_eq!(search_pill_layout(20, 40, 1.0).0, 146);
        // Too long: hint dropped instead of an abbreviated/clipped keycap.
        assert_eq!(search_pill_layout(120, 60, 1.0), (146, 0));
    }

    #[test]
    fn fits_tray_icons_with_aspect_preservation_and_optical_balance() {
        let btn = HitRect {
            x: 100,
            y: 10,
            w: 48,
            h: 48,
        };
        // Light glyph (e.g. Discord trimmed to 18x18): full 32x32 target
        let discord = fit_tray_icon_rect(btn, 18, 18, 0.30, 32);
        assert_eq!((discord.w, discord.h), (32, 32));
        assert_eq!((discord.x, discord.y), (108, 18));

        // Telegram trimmed to 61x56: preserves slight landscape aspect
        let telegram = fit_tray_icon_rect(btn, 61, 56, 0.45, 32);
        assert_eq!(telegram.w, 32);
        assert!(telegram.h >= 28 && telegram.h <= 30);

        // Flameshot full-bleed 48x48 (fill 0.78): optically compensated slightly smaller
        let flameshot = fit_tray_icon_rect(btn, 48, 48, 0.78, 32);
        assert_eq!(flameshot.w, flameshot.h);
        assert!(flameshot.w < 32 && flameshot.w >= 28);

        // Wide horizontal logo (e.g. Zero Trust 48x22): keeps aspect ratio without stretching
        let wide = fit_tray_icon_rect(btn, 48, 22, 0.61, 32);
        assert_eq!(wide.w, 32);
        assert!(wide.h >= 14 && wide.h <= 16);
    }

    #[test]
    fn single_line_clock_pill_sizes_dynamically_for_date_and_time() {
        let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../themes/catppuccin-mocha.toml");
        let theme = Theme::from_file(theme_path).expect("load test theme");
        let mut text = TextEngine::new();
        let mut canvas = Canvas::new(1920, 80).expect("alloc canvas");

        let mut tb_with_date =
            TaskbarState::new(theme.clone(), "17:46".into(), "2026-12-12".into(), false);
        tb_with_date.render(&mut canvas, &mut text, 2.0);
        let clock_full = tb_with_date
            .hit_zones
            .iter()
            .find(|(_, hit)| *hit == TaskbarHit::ClockBtn)
            .map(|(r, _)| *r)
            .expect("clock hit rect");

        let mut tb_time_only = TaskbarState::new(theme, "17:46".into(), String::new(), false);
        tb_time_only.render(&mut canvas, &mut text, 2.0);
        let clock_short = tb_time_only
            .hit_zones
            .iter()
            .find(|(_, hit)| *hit == TaskbarHit::ClockBtn)
            .map(|(r, _)| *r)
            .expect("time-only clock hit rect");

        assert!(clock_full.w > clock_short.w);
        assert!(clock_full.x > 0 && clock_full.x + clock_full.w < 1920);
        assert_eq!(clock_full.y, clock_short.y);
        assert_eq!(clock_full.h, clock_short.h);
    }

    #[test]
    fn taskbar_config_hides_telemetry_desktops_and_single_kb_layout_by_default() {
        let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../themes/catppuccin-mocha.toml");
        let theme = Theme::from_file(theme_path).expect("load test theme");
        let mut text = TextEngine::new();
        let mut canvas = Canvas::new(1920, 80).expect("alloc canvas");

        let mut tb = TaskbarState::new(theme, "17:46".into(), "2026-12-12".into(), true);
        tb.kb_layout_count = 1;
        tb.render(&mut canvas, &mut text, 2.0);
        assert!(!tb
            .hit_zones
            .iter()
            .any(|(_, h)| *h == TaskbarHit::TelemetryBtn));
        assert!(!tb
            .hit_zones
            .iter()
            .any(|(_, h)| matches!(h, TaskbarHit::DesktopBtn(_))));
        assert!(!tb
            .hit_zones
            .iter()
            .any(|(_, h)| *h == TaskbarHit::LayoutBtn));

        // Switched config off: no pills even on another desktop with windows spread
        // over several desktops, and the pinned/task area starts where it would anyway.
        tb.pinned_apps = vec![PinnedAppEntry {
            config_key: "vexel-term".into(),
            name: "Terminal".into(),
            exec: "vexel-term".into(),
            desktop_id: "vexel-term".into(),
            badge: ">_".into(),
            icon: None,
            fill_ratio_milli: 0,
        }];
        let first_pin_x = |tb: &TaskbarState| {
            tb.hit_zones
                .iter()
                .find(|(_, h)| matches!(h, TaskbarHit::PinnedBtn(_)))
                .map(|(r, _)| r.x)
                .expect("pinned app hit rect")
        };
        tb.render(&mut canvas, &mut text, 2.0);
        let before = first_pin_x(&tb);
        tb.desktop_state = DesktopStateInfo {
            active: 3,
            count: 4,
            occupied: vec![1, 3],
        };
        tb.render(&mut canvas, &mut text, 2.0);
        assert!(!tb
            .hit_zones
            .iter()
            .any(|(_, h)| matches!(h, TaskbarHit::DesktopBtn(_))));
        assert_eq!(first_pin_x(&tb), before);

        // Multiple keyboard layouts -> Auto shows layout pill
        tb.kb_layout_count = 2;
        tb.render(&mut canvas, &mut text, 2.0);
        assert!(tb
            .hit_zones
            .iter()
            .any(|(_, h)| *h == TaskbarHit::LayoutBtn));

        // Explicit toggles enable telemetry & desktops
        tb.config.show_telemetry = true;
        tb.config.show_desktops = true;
        tb.render(&mut canvas, &mut text, 2.0);
        assert!(tb
            .hit_zones
            .iter()
            .any(|(_, h)| *h == TaskbarHit::TelemetryBtn));
        assert!(tb
            .hit_zones
            .iter()
            .any(|(_, h)| matches!(h, TaskbarHit::DesktopBtn(_))));
    }

    #[test]
    fn tray_icons_without_a_place_are_in_the_overflow_menu() {
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let mut text = TextEngine::new();
        let mut tb = TaskbarState::new(theme, "17:46".into(), "2026-12-12".into(), true);
        for (count, shown, listed) in [(0, 0, 0), (9, 9, 0), (10, 10, 0), (11, 9, 2), (25, 9, 16)] {
            tb.tray_items = (0..count)
                .map(|i| TrayItem {
                    key: format!(":1.{i}/Item"),
                    service: format!(":1.{i}"),
                    object_path: "/Item".into(),
                    id: format!("app{i}"),
                    title: String::new(),
                    icon_name: String::new(),
                    icon_theme_path: String::new(),
                    menu_path: None,
                    item_is_menu: false,
                    needs_attention: false,
                    pixmap: None,
                    fill_ratio_milli: 0,
                })
                .collect();
            let mut canvas = Canvas::new(1920, 48).unwrap();
            tb.render(&mut canvas, &mut text, 1.0);
            let hits = |want: fn(&TaskbarHit) -> bool| {
                tb.hit_zones.iter().filter(|(_, hit)| want(hit)).count()
            };
            assert_eq!(hits(|h| matches!(h, TaskbarHit::TrayBtn(_))), shown);
            assert_eq!(tb.tray_overflow().len(), listed);
            assert_eq!(
                hits(|h| *h == TaskbarHit::TrayOverflowBtn),
                usize::from(listed > 0)
            );
            assert_eq!(shown + listed, count);
        }
    }

    #[test]
    fn buttons_reach_down_to_the_edge_of_the_screen() {
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let mut text = TextEngine::new();
        for scale in [1.0f32, 1.5, 2.0] {
            let mut canvas =
                Canvas::new((1920.0 * scale) as u32, (48.0 * scale) as u32).expect("canvas");
            let mut tb =
                TaskbarState::new(theme.clone(), "17:46".into(), "2026-12-12".into(), true);
            tb.render(&mut canvas, &mut text, scale);
            for (x, y) in [(0.0, 47.99), (0.0, 47.0), (3.0, 30.0), (30.0, 47.99)] {
                assert_eq!(tb.hit_test(x, y), Some(TaskbarHit::StartBtn), "{x} {y}");
            }
            let (clock, _) = tb
                .hit_zones
                .iter()
                .find(|(_, hit)| *hit == TaskbarHit::ClockBtn)
                .unwrap();
            let x = f64::from(clock.x + clock.w / 2) / f64::from(scale);
            assert_eq!(tb.hit_test(x, 47.99), Some(TaskbarHit::ClockBtn));
        }
    }

    #[test]
    fn taskbar_drag_drop_index_and_external_pin_zone_work() {
        let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../themes/catppuccin-mocha.toml");
        let theme = Theme::from_file(theme_path).expect("load test theme");
        let mut text = TextEngine::new();
        let mut canvas = Canvas::new(1920, 80).expect("alloc canvas");

        let mut tb = TaskbarState::new(theme, "18:45".into(), "2026-12-13".into(), true);
        tb.pinned_apps = vec![
            PinnedAppEntry {
                config_key: "vexel-term".into(),
                name: "Terminal".into(),
                exec: "vexel-term".into(),
                desktop_id: "vexel-term".into(),
                badge: ">_".into(),
                icon: None,
                fill_ratio_milli: 0,
            },
            PinnedAppEntry {
                config_key: "vexel-files".into(),
                name: "Files".into(),
                exec: "vexel-files".into(),
                desktop_id: "vexel-files".into(),
                badge: "FS".into(),
                icon: None,
                fill_ratio_milli: 0,
            },
        ];
        tb.windows = vec![
            WindowInfo {
                id: 1,
                toplevel_id: String::new(),
                app_id: "vexel-term".into(),
                title: "Terminal".into(),
                output: "eDP-1".into(),
                desktop: 1,
                focused: true,
                minimized: false,
                sticky: false,
                snap: None,
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            WindowInfo {
                id: 2,
                toplevel_id: String::new(),
                app_id: "vexel-files".into(),
                title: "Files".into(),
                output: "eDP-1".into(),
                desktop: 1,
                focused: false,
                minimized: false,
                sticky: false,
                snap: None,
                x: 100,
                y: 100,
                width: 800,
                height: 600,
            },
        ];
        tb.drag_visual = Some(TaskbarDragVisual::ExternalPin {
            label: "Store".into(),
            insert_idx: Some(1),
        });
        tb.render(&mut canvas, &mut text, 2.0);

        assert_eq!(tb.pinned_rects.len(), 2);
        assert_eq!(tb.task_rects.len(), 2);
        let zone = tb.pinned_zone.expect("pinned zone recorded");

        // Drop before first pinned icon -> index 0
        let first_left_logical = (tb.pinned_rects[0].x as f64) / 2.0;
        assert_eq!(
            tb.hit_pinned_drop_zone(first_left_logical, 16.0, 40),
            Some(0)
        );

        // Drop after last pinned icon -> index 2
        let last_right_logical = ((tb.pinned_rects[1].x + tb.pinned_rects[1].w) as f64 + 6.0) / 2.0;
        assert_eq!(
            tb.hit_pinned_drop_zone(last_right_logical, 16.0, 40),
            Some(2)
        );

        // Outside vertical band -> None
        assert_eq!(
            tb.hit_pinned_drop_zone((zone.x as f64) / 2.0, -40.0, 40),
            None
        );

        // Task button drop indices
        let task0_left = (tb.task_rects[0].1.x as f64 + 4.0) / 2.0;
        let task1_right = ((tb.task_rects[1].1.x + tb.task_rects[1].1.w) as f64 - 4.0) / 2.0;
        assert_eq!(tb.task_drop_index(task0_left), Some(0));
        assert_eq!(tb.task_drop_index(task1_right), Some(1));
    }
}
