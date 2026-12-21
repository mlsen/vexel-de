use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::taskbar::HitRect;

pub const CAL_WIDTH: u32 = 364;
pub const CAL_HEIGHT: u32 = 418;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarHit {
    PrevMonth,
    NextMonth,
    Today,
    OpenDateTimeSettings,
    Close,
}

pub fn local_today_ymd() -> (i32, u32, u32) {
    let tm = crate::time::local_now_tm();
    (
        tm.tm_year + 1900,
        (tm.tm_mon + 1).clamp(1, 12) as u32,
        tm.tm_mday.clamp(1, 31) as u32,
    )
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Returns Monday = 0 .. Sunday = 6 for a Gregorian date.
pub fn weekday_monday_zero(year: i32, month: u32, day: u32) -> u32 {
    // Sakamoto's algorithm (returns 0 = Sunday .. 6 = Saturday)
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    let m = month.clamp(1, 12) as usize;
    if m < 3 {
        y -= 1;
    }
    let sunday_zero = (y + y / 4 - y / 100 + y / 400 + T[m - 1] + day as i32).rem_euclid(7) as u32;
    (sunday_zero + 6) % 7
}

fn day_of_year(year: i32, month: u32, day: u32) -> u32 {
    let mut acc = 0;
    for m in 1..month.clamp(1, 12) {
        acc += days_in_month(year, m);
    }
    acc + day
}

/// Computes ISO-8601 week number (`1..=53`, German "Kalenderwoche").
pub fn iso_week_number(year: i32, month: u32, day: u32) -> u32 {
    let doy = day_of_year(year, month, day) as i32;
    let dow = (weekday_monday_zero(year, month, day) + 1) as i32; // 1=Mon..7=Sun
    let w = (doy - dow + 10) / 7;
    if w < 1 {
        iso_weeks_in_year(year - 1)
    } else if w as u32 > iso_weeks_in_year(year) {
        1
    } else {
        w as u32
    }
}

fn iso_weeks_in_year(year: i32) -> u32 {
    let jan1 = weekday_monday_zero(year, 1, 1);
    let dec31 = weekday_monday_zero(year, 12, 31);
    // Thursday is index 3 (Mon=0)
    if jan1 == 3 || dec31 == 3 {
        53
    } else {
        52
    }
}

pub fn month_name_localized(month: u32) -> String {
    vexel_i18n::month_name(month)
}

pub struct CalendarState {
    pub view_year: i32,
    pub view_month: u32,
    pub today_ymd: (i32, u32, u32),
    pub hovered: Option<CalendarHit>,
    pub hit_zones: Vec<(HitRect, CalendarHit)>,
    pub render_scale: f32,
}

impl CalendarState {
    pub fn new_today() -> Self {
        let today = local_today_ymd();
        Self::new(today)
    }

    pub fn new(today_ymd: (i32, u32, u32)) -> Self {
        Self {
            view_year: today_ymd.0,
            view_month: today_ymd.1.clamp(1, 12),
            today_ymd,
            hovered: None,
            hit_zones: Vec::new(),
            render_scale: 2.0,
        }
    }

    pub fn prev_month(&mut self) {
        if self.view_month <= 1 {
            self.view_month = 12;
            self.view_year -= 1;
        } else {
            self.view_month -= 1;
        }
    }

    pub fn next_month(&mut self) {
        if self.view_month >= 12 {
            self.view_month = 1;
            self.view_year += 1;
        } else {
            self.view_month += 1;
        }
    }

    pub fn prev_year(&mut self) {
        self.view_year -= 1;
    }

    pub fn next_year(&mut self) {
        self.view_year += 1;
    }

    pub fn refresh_today(&mut self) {
        self.today_ymd = local_today_ymd();
    }

    pub fn jump_today(&mut self) {
        self.today_ymd = local_today_ymd();
        self.view_year = self.today_ymd.0;
        self.view_month = self.today_ymd.1;
    }

    pub fn hit_test(&self, px: f64, py: f64) -> Option<CalendarHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in &self.hit_zones {
            if rect.contains(px * s, py * s) {
                return Some(*hit);
            }
        }
        None
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        clock_time: &str,
        clock_date: &str,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 252));
        let card = Color::from_hex_or(&theme.colors.titlebar, Color::rgba(20, 23, 31, 255));
        let border = if is_fluent {
            Color::rgba(158, 184, 236, 62)
        } else {
            Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let hover_bg = if theme.meta.appearance == Appearance::Light {
            Color::rgba(15, 23, 42, 16)
        } else if is_fluent {
            Color::rgba(160, 186, 240, 28)
        } else {
            Color::rgba(255, 255, 255, 18)
        };
        let panel_bg = bg.with_alpha(if is_fluent { 224 } else { 248 });

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let radius = (theme.geometry.popover_radius.max(6) as f32) * s;
        let btn_r = (5.0 * s).clamp(4.0, 8.0);
        let pad = (14.0 * s).round() as i32;

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, panel_bg);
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

        // 1. Top clock & date header + Today + Close buttons
        let hdr_h = (36.0 * s).round() as i32;
        text.draw_text(
            canvas,
            clock_time,
            pad,
            y,
            (110.0 * s).round() as i32,
            (22.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (18.0 * s).clamp(14.0, 44.0),
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        let today_kw = iso_week_number(self.today_ymd.0, self.today_ymd.1, self.today_ymd.2);
        let week_abbr = vexel_i18n::t("shell.calendar.week_abbr");
        text.draw_text(
            canvas,
            &format!("{clock_date}  ·  {week_abbr} {today_kw:02}"),
            pad,
            y + (22.0 * s).round() as i32,
            (180.0 * s).round() as i32,
            (14.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (10.5 * s).clamp(9.0, 26.0),
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );

        let close_w = (24.0 * s).round() as i32;
        let today_w = (54.0 * s).round() as i32;
        let btn_h = (24.0 * s).round() as i32;
        let today_rect = HitRect {
            x: w - pad - close_w - (6.0 * s).round() as i32 - today_w,
            y,
            w: today_w,
            h: btn_h,
        };
        let is_viewing_today =
            self.view_year == self.today_ymd.0 && self.view_month == self.today_ymd.1;
        canvas.fill_rounded_rect(
            today_rect.x as f32,
            today_rect.y as f32,
            today_rect.w as f32,
            today_rect.h as f32,
            btn_r,
            if self.hovered == Some(CalendarHit::Today) {
                accent.with_alpha(72)
            } else if !is_viewing_today {
                accent.with_alpha(38)
            } else {
                card
            },
        );
        let today_lbl = vexel_i18n::t("shell.calendar.today");
        text.draw_text(
            canvas,
            &today_lbl,
            today_rect.x,
            today_rect.y,
            today_rect.w,
            today_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (11.0 * s).clamp(9.5, 28.0),
                bold: !is_viewing_today,
                color: if !is_viewing_today { accent } else { text_sec },
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((today_rect, CalendarHit::Today));

        let close_rect = HitRect {
            x: w - pad - close_w,
            y,
            w: close_w,
            h: btn_h,
        };
        if self.hovered == Some(CalendarHit::Close) {
            canvas.fill_rounded_rect(
                close_rect.x as f32,
                close_rect.y as f32,
                close_rect.w as f32,
                close_rect.h as f32,
                btn_r,
                hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "×",
            close_rect.x,
            close_rect.y,
            close_rect.w,
            close_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (14.0 * s).clamp(11.0, 32.0),
                bold: false,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((close_rect, CalendarHit::Close));

        y += hdr_h + (8.0 * s).round() as i32;
        canvas.fill_rect(pad as f32, y as f32, (w - pad * 2) as f32, 1.0, border);
        y += (8.0 * s).round() as i32;

        // 2. Month navigation bar: [<]   Monat Jahr   [>]
        let nav_h = (28.0 * s).round() as i32;
        let nav_btn_w = (28.0 * s).round() as i32;
        let prev_rect = HitRect {
            x: pad,
            y,
            w: nav_btn_w,
            h: nav_h,
        };
        let next_rect = HitRect {
            x: w - pad - nav_btn_w,
            y,
            w: nav_btn_w,
            h: nav_h,
        };
        for (rect, hit, glyph) in [
            (prev_rect, CalendarHit::PrevMonth, "<"),
            (next_rect, CalendarHit::NextMonth, ">"),
        ] {
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                btn_r,
                if self.hovered == Some(hit) {
                    hover_bg
                } else {
                    card
                },
            );
            text.draw_text(
                canvas,
                glyph,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (13.0 * s).clamp(10.0, 30.0),
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((rect, hit));
        }

        let month_title = format!(
            "{} {}",
            month_name_localized(self.view_month),
            self.view_year
        );
        text.draw_text(
            canvas,
            &month_title,
            prev_rect.x + prev_rect.w + (4.0 * s).round() as i32,
            y,
            next_rect.x - (prev_rect.x + prev_rect.w) - (8.0 * s).round() as i32,
            nav_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (13.0 * s).clamp(11.0, 32.0),
                bold: true,
                color: text_pri,
                align: TextAlign::Center,
            },
        );
        y += nav_h + (8.0 * s).round() as i32;

        // 3. Weekday header row (KW + Mo..So)
        let inner_w = w - pad * 2;
        let cell_w = inner_w / 8;
        let hdr_row_h = (22.0 * s).round() as i32;
        let wd_short = vexel_i18n::weekdays_short();
        let col_labels: [String; 8] = [
            week_abbr,
            wd_short[0].clone(),
            wd_short[1].clone(),
            wd_short[2].clone(),
            wd_short[3].clone(),
            wd_short[4].clone(),
            wd_short[5].clone(),
            wd_short[6].clone(),
        ];
        for (col, lbl) in col_labels.iter().enumerate() {
            let cx = pad + (col as i32) * cell_w;
            text.draw_text(
                canvas,
                lbl.as_str(),
                cx,
                y,
                cell_w,
                hdr_row_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (10.5 * s).clamp(9.0, 26.0),
                    bold: col > 0,
                    color: if col == 0 {
                        text_mut
                    } else if col >= 6 {
                        accent.with_alpha(195)
                    } else {
                        text_sec
                    },
                    align: TextAlign::Center,
                },
            );
        }
        y += hdr_row_h + (4.0 * s).round() as i32;

        // 4. 6-row x 7-day calendar grid with leading KW column
        let first_dow = weekday_monday_zero(self.view_year, self.view_month, 1);
        let cur_days = days_in_month(self.view_year, self.view_month);
        let (prev_y, prev_m) = if self.view_month == 1 {
            (self.view_year - 1, 12)
        } else {
            (self.view_year, self.view_month - 1)
        };
        let (next_y, next_m) = if self.view_month == 12 {
            (self.view_year + 1, 1)
        } else {
            (self.view_year, self.view_month + 1)
        };
        let prev_days = days_in_month(prev_y, prev_m);

        // The grid ends above the footer link: six-week months (e.g. a 31-day month that
        // starts on a Saturday) need the last row, which the footer must not paint over.
        let foot_h = (30.0 * s).round() as i32;
        let foot_y = h - pad - foot_h;
        let grid_bottom = foot_y - (8.0 * s).round() as i32;
        let cell_h = ((grid_bottom - y) / 6).max((24.0 * s).round() as i32);
        let day_sz = (11.5 * s).clamp(10.0, 28.0);
        let kw_sz = (10.0 * s).clamp(8.5, 24.0);

        for row in 0..6i32 {
            let ry = y + row * cell_h;
            let row_start_offset = row * 7 - first_dow as i32;
            // Compute date of Monday in this row to determine ISO week number
            let (kw_y, kw_m, kw_d) = resolve_cell_date(
                row_start_offset,
                self.view_year,
                self.view_month,
                cur_days,
                prev_y,
                prev_m,
                prev_days,
                next_y,
                next_m,
            );
            let kw = iso_week_number(kw_y, kw_m, kw_d);
            text.draw_text(
                canvas,
                &format!("{kw:02}"),
                pad,
                ry,
                cell_w,
                cell_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: kw_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );

            for dow in 0..7i32 {
                let offset = row_start_offset + dow;
                let (cy, cm, cd) = resolve_cell_date(
                    offset,
                    self.view_year,
                    self.view_month,
                    cur_days,
                    prev_y,
                    prev_m,
                    prev_days,
                    next_y,
                    next_m,
                );
                let in_month = cm == self.view_month && cy == self.view_year;
                let is_today = (cy, cm, cd) == self.today_ymd;
                let cx = pad + (dow + 1) * cell_w;

                if is_today {
                    let inset = (3.0 * s).round() as i32;
                    canvas.fill_rounded_rect(
                        (cx + inset) as f32,
                        (ry + inset) as f32,
                        (cell_w - inset * 2).max(12) as f32,
                        (cell_h - inset * 2).max(12) as f32,
                        btn_r,
                        accent,
                    );
                }

                let fg = if is_today {
                    accent_txt
                } else if !in_month {
                    // Clearly dimmer than weekend days (text_sec), which sit close to
                    // text_muted in most themes.
                    text_mut.with_alpha(115)
                } else if dow >= 5 {
                    text_sec
                } else {
                    text_pri
                };

                text.draw_text(
                    canvas,
                    &cd.to_string(),
                    cx,
                    ry,
                    cell_w,
                    cell_h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: day_sz,
                        bold: is_today,
                        color: fg,
                        align: TextAlign::Center,
                    },
                );
            }
        }

        // Footer link button: Date & Time Settings
        let foot_rect = HitRect {
            x: pad,
            y: foot_y,
            w: w - pad * 2,
            h: foot_h,
        };
        let foot_hov = self.hovered == Some(CalendarHit::OpenDateTimeSettings);
        canvas.fill_rounded_rect(
            foot_rect.x as f32,
            foot_rect.y as f32,
            foot_rect.w as f32,
            foot_rect.h as f32,
            btn_r,
            if foot_hov {
                accent.with_alpha(52)
            } else {
                card
            },
        );
        canvas.stroke_rounded_rect(
            foot_rect.x as f32,
            foot_rect.y as f32,
            foot_rect.w as f32,
            foot_rect.h as f32,
            btn_r,
            (1.0 * s).max(1.0),
            if foot_hov { accent } else { border },
        );
        let foot_lbl = vexel_i18n::t("shell.calendar.open_time_settings");
        text.draw_text(
            canvas,
            &foot_lbl,
            foot_rect.x + (10.0 * s).round() as i32,
            foot_rect.y,
            foot_rect.w - (28.0 * s).round() as i32,
            foot_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (11.5 * s).clamp(9.5, 28.0),
                bold: true,
                color: if foot_hov { text_pri } else { text_sec },
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            "↗",
            foot_rect.x + foot_rect.w - (24.0 * s).round() as i32,
            foot_rect.y,
            (18.0 * s).round() as i32,
            foot_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (12.0 * s).clamp(10.0, 28.0),
                bold: true,
                color: if foot_hov { accent } else { text_sec },
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((foot_rect, CalendarHit::OpenDateTimeSettings));
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_cell_date(
    offset_zero_based: i32,
    view_year: i32,
    view_month: u32,
    cur_days: u32,
    prev_y: i32,
    prev_m: u32,
    prev_days: u32,
    next_y: i32,
    next_m: u32,
) -> (i32, u32, u32) {
    if offset_zero_based < 0 {
        let day = (prev_days as i32 + offset_zero_based + 1).max(1) as u32;
        (prev_y, prev_m, day)
    } else if (offset_zero_based as u32) < cur_days {
        (view_year, view_month, offset_zero_based as u32 + 1)
    } else {
        let day = (offset_zero_based as u32 - cur_days + 1).max(1);
        (next_y, next_m, day)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gregorian_leap_year_weekday_and_iso_week_math() {
        assert!(is_leap_year(2000));
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(1900));
        assert!(!is_leap_year(2026));

        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);

        // 2024-02-29 was Thursday (index 3)
        assert_eq!(weekday_monday_zero(2024, 2, 29), 3);
        // 2026-12-11 is Friday (index 4)
        assert_eq!(weekday_monday_zero(2026, 12, 11), 4);
        // 2026-01-01 is Thursday -> ISO KW 1
        assert_eq!(iso_week_number(2026, 1, 1), 1);
        // 2020-12-31 was ISO KW 53
        assert_eq!(iso_week_number(2020, 12, 31), 53);
    }

    #[test]
    fn calendar_navigation_and_rendering_work() {
        let mut cal = CalendarState::new((2026, 1, 15));
        cal.prev_month();
        assert_eq!((cal.view_year, cal.view_month), (2025, 12));
        cal.next_month();
        assert_eq!((cal.view_year, cal.view_month), (2026, 1));

        let theme = Theme::from_file(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../themes/catppuccin-frappe.toml"),
        )
        .unwrap();
        let mut canvas = Canvas::new(CAL_WIDTH * 2, CAL_HEIGHT * 2).unwrap();
        let mut text = TextEngine::new();
        cal.render(&mut canvas, &mut text, &theme, "23:45", "15.01.2026", 2.0);
        // Must expose PrevMonth, NextMonth, Today, Close hit zones
        assert!(cal
            .hit_zones
            .iter()
            .any(|(_, h)| *h == CalendarHit::PrevMonth));
        assert!(cal
            .hit_zones
            .iter()
            .any(|(_, h)| *h == CalendarHit::NextMonth));
        assert!(cal.hit_zones.iter().any(|(_, h)| *h == CalendarHit::Today));
        assert!(cal.hit_zones.iter().any(|(_, h)| *h == CalendarHit::Close));
    }

    #[test]
    fn sixth_week_row_is_not_covered_by_the_footer() {
        // August 2026 starts on a Saturday, so the 31st (a Monday) sits alone in row six.
        let mut cal = CalendarState::new((2026, 8, 31));
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let accent = Color::from_hex(&theme.colors.accent).unwrap();
        let (w, h) = (CAL_WIDTH * 2, CAL_HEIGHT * 2);
        let mut canvas = Canvas::new(w, h).unwrap();
        let mut text = TextEngine::new();
        cal.render(&mut canvas, &mut text, &theme, "23:45", "31.08.2026", 2.0);

        // Bounding box of the opaque "today" highlight (the only solid accent fill).
        let px = canvas.as_rgba_bytes();
        let (mut x0, mut x1, mut y0, mut y1) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                if px[o..o + 4] == [accent.r, accent.g, accent.b, 255] {
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                    y0 = y0.min(y);
                    y1 = y1.max(y);
                }
            }
        }
        assert!(x0 < x1 && y0 < y1, "today highlight not drawn");
        let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
        assert!(
            bh * 4 >= bw * 3,
            "today cell in the sixth row is cut off: {bw}x{bh}"
        );
        // ...and it ends above the footer link.
        let (foot, _) = cal
            .hit_zones
            .iter()
            .find(|(_, hit)| *hit == CalendarHit::OpenDateTimeSettings)
            .unwrap();
        assert!((y1 as i32) < foot.y);
    }
}
