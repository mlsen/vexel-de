use std::collections::VecDeque;

use vexel_i18n::format_decimal;
use vexel_protocol::Theme;
use vexel_ui::{
    draw_confirm_modal, Canvas, Color, ModalFocus, ScrollbarHit, ScrollbarMetrics, TextAlign,
    TextEngine, TextInput, TextInputDrawResult, TextStyle, UiRect,
};

use crate::metrics::{format_kib, ProcEntry, ProcSortCol, SystemSnapshot, UserServiceInfo};

pub const TOP_BAR_H: f32 = 42.0;
pub const TOOLBAR_H: f32 = 38.0;
pub const HEADER_H: f32 = 28.0;
pub const ROW_H: f32 = 26.0;
pub const STATUS_H: f32 = 26.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskMgrTab {
    Processes,
    Performance,
    VexelDe,
    Services,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskMgrHit {
    Tab(TaskMgrTab),
    ToggleFreeze,
    FilterBox,
    FilterClear,
    BtnTerminate,
    BtnKill,
    BtnPauseResume,
    SortCol(ProcSortCol),
    ProcRow(i32),
    SvcRow(usize),
    SvcStart,
    SvcStop,
    SvcRestart,
    SvcRefresh,
}

#[derive(Debug, Clone)]
struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hit: TaskMgrHit,
}

pub struct RenderState<'a> {
    pub theme: &'a Theme,
    pub tab: TaskMgrTab,
    pub snapshot: &'a SystemSnapshot,
    pub sort_col: ProcSortCol,
    pub sort_asc: bool,
    pub filter_focused: bool,
    pub paused_refresh: bool,
    pub dragging_scrollbar: bool,
    pub confirm_kill: Option<ConfirmSignal<'a>>,
    pub selected_pid: Option<i32>,
    pub services: &'a [UserServiceInfo],
    pub service_busy: bool,
    pub selected_service: Option<usize>,
    pub scroll_row: usize,
    pub hovered: Option<TaskMgrHit>,
    pub status_msg: &'a str,
}

/// A signal waiting for the user's confirmation in the modal.
#[derive(Debug, Clone, Copy)]
pub struct ConfirmSignal<'a> {
    pub pid: i32,
    pub name: &'a str,
    pub signal: &'a str,
    /// Target keeps the session alive: warn that ending it logs the user out
    pub session_critical: bool,
    /// The button that Enter presses.
    pub focus: ModalFocus,
}

pub struct TaskMgrRenderer {
    hits: Vec<HitRect>,
    pub visible_rows: usize,
    pub filter_input_draw: Option<TextInputDrawResult>,
    pub scrollbar: Option<ScrollbarMetrics>,
    pub hovered_scrollbar: bool,
    pub hovered_confirm: Option<bool>,
    pub confirm_rects: Option<(UiRect, UiRect)>,
}

impl TaskMgrRenderer {
    pub fn new() -> Self {
        Self {
            hits: Vec::with_capacity(128),
            visible_rows: 16,
            filter_input_draw: None,
            scrollbar: None,
            hovered_scrollbar: false,
            hovered_confirm: None,
            confirm_rects: None,
        }
    }

    pub fn hit_test_scrollbar(
        &self,
        px: f32,
        py: f32,
        scale: f32,
    ) -> Option<(ScrollbarMetrics, ScrollbarHit)> {
        let sb = self.scrollbar?;
        let hit = sb.hit_test(px, py, 5.0 * scale);
        if hit != ScrollbarHit::None {
            Some((sb, hit))
        } else {
            None
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<TaskMgrHit> {
        // Iterate in reverse so topmost elements match first
        for h in self.hits.iter().rev() {
            if px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h {
                return Some(h.hit);
            }
        }
        None
    }

    fn push_hit(&mut self, x: f32, y: f32, w: f32, h: f32, hit: TaskMgrHit) {
        self.hits.push(HitRect { x, y, w, h, hit });
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        scale: f32,
        st: &RenderState<'_>,
        filter_input: &mut TextInput,
    ) {
        self.hits.clear();
        self.filter_input_draw = None;
        self.scrollbar = None;
        self.confirm_rects = None;

        let w = canvas.width() as f32;
        let h = canvas.height() as f32;
        let s = vexel_ui::ui_layout_scale(scale);

        let c_bg = Color::from_hex(&st.theme.colors.bg).unwrap_or(Color::rgba(19, 22, 29, 255));
        let c_surface =
            Color::from_hex(&st.theme.colors.surface).unwrap_or(Color::rgba(28, 32, 42, 255));
        let c_title =
            Color::from_hex(&st.theme.colors.titlebar).unwrap_or(Color::rgba(23, 27, 35, 255));
        let c_border =
            Color::from_hex(&st.theme.colors.border).unwrap_or(Color::rgba(50, 56, 70, 255));
        let c_accent =
            Color::from_hex(&st.theme.colors.accent).unwrap_or(Color::rgba(92, 162, 255, 255));
        let c_accent_txt = Color::from_hex(&st.theme.colors.accent_text).unwrap_or(Color::WHITE);
        let c_text = Color::from_hex(&st.theme.colors.text_primary)
            .unwrap_or(Color::rgba(235, 240, 248, 255));
        let c_text_sec = Color::from_hex(&st.theme.colors.text_secondary)
            .unwrap_or(Color::rgba(165, 176, 195, 255));
        let c_muted =
            Color::from_hex(&st.theme.colors.text_muted).unwrap_or(Color::rgba(115, 125, 145, 255));
        let c_ok = Color::from_hex(&st.theme.colors.ok).unwrap_or(Color::rgba(82, 206, 142, 255));
        let c_warn =
            Color::from_hex(&st.theme.colors.warn).unwrap_or(Color::rgba(242, 188, 72, 255));
        let c_err = Color::from_hex(&st.theme.colors.err).unwrap_or(Color::rgba(235, 92, 102, 255));

        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        canvas.clear(c_bg);

        // 1. Top Navigation & Live Summary Bar
        let top_h = (TOP_BAR_H * s).round();
        canvas.fill_rect_fast(0, 0, w as i32, top_h as i32, c_title);
        canvas.fill_rect_fast(0, top_h as i32 - 1, w as i32, 1, c_border);

        let tabs = [
            (
                TaskMgrTab::Processes,
                vexel_i18n::t("taskmgr.tab_processes"),
            ),
            (
                TaskMgrTab::Performance,
                vexel_i18n::t("taskmgr.tab_performance"),
            ),
            (TaskMgrTab::VexelDe, vexel_i18n::t("taskmgr.tab_vexel")),
            (TaskMgrTab::Services, vexel_i18n::t("taskmgr.tab_services")),
        ];

        let mut tx = 12.0 * s;
        let tab_h = 28.0 * s;
        let tab_y = (top_h - tab_h) * 0.5;
        for (tab_id, label) in tabs {
            let active = st.tab == tab_id;
            let hovered = st.hovered == Some(TaskMgrHit::Tab(tab_id));
            let tab_w = (88.0 * s).max(
                text.measure_width(
                    &label,
                    TextStyle {
                        font_family: ui_font,
                        size: 13.0 * s,
                        bold: active,
                        ..Default::default()
                    },
                ) + 28.0 * s,
            );

            let bg_col = if active {
                c_accent.with_alpha(46)
            } else if hovered {
                c_surface
            } else {
                Color::rgba(0, 0, 0, 0)
            };
            if bg_col.a > 0 {
                canvas.fill_rounded_rect(tx, tab_y, tab_w, tab_h, 6.0 * s, bg_col);
            }
            if active {
                canvas.fill_rounded_rect(
                    tx + 8.0 * s,
                    top_h - 3.0 * s,
                    tab_w - 16.0 * s,
                    3.0 * s,
                    1.5 * s,
                    c_accent,
                );
            }

            text.draw_text(
                canvas,
                &label,
                tx as i32,
                tab_y as i32,
                tab_w as i32,
                tab_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 13.0 * s,
                    bold: active,
                    color: if active { c_text } else { c_text_sec },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            self.push_hit(tx, tab_y, tab_w, tab_h, TaskMgrHit::Tab(tab_id));
            tx += tab_w + 6.0 * s;
        }

        // Freeze / Resume live sampling pill (`Space`) — drawn as crisp vector glyphs
        // instead of Unicode `⏸` (U+23F8) so cosmic-text doesn't fall back across Noto fonts.
        let frz_w = 28.0 * s;
        let frz_hov = st.hovered == Some(TaskMgrHit::ToggleFreeze);
        canvas.fill_rounded_rect(
            tx,
            tab_y,
            frz_w,
            tab_h,
            6.0 * s,
            if st.paused_refresh {
                c_warn.with_alpha(52)
            } else if frz_hov {
                c_surface
            } else {
                Color::rgba(0, 0, 0, 0)
            },
        );
        if st.paused_refresh || frz_hov {
            canvas.stroke_rounded_rect(
                tx,
                tab_y,
                frz_w,
                tab_h,
                6.0 * s,
                1.0,
                if st.paused_refresh { c_warn } else { c_border },
            );
        }
        let icon_col = if st.paused_refresh {
            c_warn
        } else {
            c_text_sec
        };
        let icx = tx + frz_w * 0.5;
        let icy = tab_y + tab_h * 0.5;
        if st.paused_refresh {
            // Play triangle
            let h = 5.0 * s;
            let w_tri = 7.0 * s;
            let x0 = icx - w_tri * 0.4;
            let steps = (h * 2.0).ceil().max(2.0) as i32;
            for i in 0..=steps {
                let dy = -h + (i as f32 / steps as f32) * (2.0 * h);
                let frac = 1.0 - (dy.abs() / h).clamp(0.0, 1.0);
                let span = (w_tri * frac).max(1.0);
                canvas.fill_rect(x0, icy + dy, span, 1.2, icon_col);
            }
        } else {
            // Pause double bars
            let bw = (2.4 * s).max(2.0);
            let bh = 10.0 * s;
            let gap = 2.6 * s;
            canvas.fill_rounded_rect(
                icx - gap * 0.5 - bw,
                icy - bh * 0.5,
                bw,
                bh,
                1.0 * s,
                icon_col,
            );
            canvas.fill_rounded_rect(icx + gap * 0.5, icy - bh * 0.5, bw, bh, 1.0 * s, icon_col);
        }
        self.push_hit(tx, tab_y, frz_w, tab_h, TaskMgrHit::ToggleFreeze);
        tx += frz_w + 6.0 * s;

        // Right-side live summary pills (CPU / RAM / Core VEXEL DE PSS)
        let de_mib = if st.snapshot.vexel_core_pss_kib > 0 {
            st.snapshot.vexel_core_pss_kib as f64 / 1024.0
        } else {
            st.snapshot.vexel_pss_kib as f64 / 1024.0
        };
        let de_color = if de_mib <= 50.0 {
            c_ok
        } else if de_mib <= 80.0 {
            c_warn
        } else {
            c_err
        };
        let cpu_color = if st.snapshot.cpu_total_pct >= 80.0 {
            c_err
        } else if st.snapshot.cpu_total_pct >= 45.0 {
            c_warn
        } else {
            c_accent
        };

        let mem_used_gib = st.snapshot.mem_used_kib as f64 / (1024.0 * 1024.0);
        let mem_tot_gib = st.snapshot.mem_total_kib.max(1) as f64 / (1024.0 * 1024.0);
        let pills = [
            (format!("DE {} MiB", format_decimal(de_mib, 1)), de_color),
            (
                format!(
                    "RAM {}/{} GiB",
                    format_decimal(mem_used_gib, 1),
                    format_decimal(mem_tot_gib, 1)
                ),
                c_text_sec,
            ),
            (
                format!(
                    "CPU {:>4}%",
                    format_decimal(st.snapshot.cpu_total_pct.into(), 1)
                ),
                cpu_color,
            ),
        ];

        let mut rx = w - 12.0 * s;
        for (pill_txt, dot_col) in pills {
            let pw = text.measure_width(
                &pill_txt,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: true,
                    ..Default::default()
                },
            ) + 26.0 * s;
            if rx - pw < tx + 8.0 * s {
                break;
            }
            rx -= pw;
            let py = (top_h - 24.0 * s) * 0.5;
            canvas.fill_rounded_rect(rx, py, pw, 24.0 * s, 6.0 * s, c_surface);
            canvas.stroke_rounded_rect(rx, py, pw, 24.0 * s, 6.0 * s, 1.0, c_border);
            canvas.fill_rounded_rect(
                rx + 7.0 * s,
                py + 8.5 * s,
                7.0 * s,
                7.0 * s,
                3.5 * s,
                dot_col,
            );
            text.draw_text(
                canvas,
                &pill_txt,
                (rx + 18.0 * s) as i32,
                py as i32,
                (pw - 22.0 * s) as i32,
                (24.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                },
            );
            rx -= 6.0 * s;
        }

        // 2. Main Tab Content Area
        let status_h = (STATUS_H * s).round();
        let body_y = top_h;
        let body_h = (h - top_h - status_h).max(40.0);

        match st.tab {
            TaskMgrTab::Processes => {
                self.render_processes_tab(
                    canvas,
                    text,
                    s,
                    w,
                    body_y,
                    body_h,
                    st,
                    filter_input,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_warn,
                    c_err,
                );
            }
            TaskMgrTab::Performance => {
                self.render_performance_tab(
                    canvas, text, s, w, body_y, body_h, st, c_surface, c_border, c_accent, c_text,
                    c_text_sec, c_muted, c_ok, c_warn, c_err,
                );
            }
            TaskMgrTab::VexelDe => {
                self.render_vexel_tab(
                    canvas, text, s, w, body_y, body_h, st, c_bg, c_surface, c_border, c_accent,
                    c_text, c_text_sec, c_muted, c_ok, c_warn, c_err,
                );
            }
            TaskMgrTab::Services => {
                self.render_services_tab(
                    canvas,
                    text,
                    s,
                    w,
                    body_y,
                    body_h,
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
                    c_warn,
                    c_err,
                );
            }
        }

        // 3. Bottom Status Bar
        let sy = h - status_h;
        canvas.fill_rect_fast(0, sy as i32, w as i32, status_h as i32, c_title);
        canvas.fill_rect_fast(0, sy as i32, w as i32, 1, c_border);

        let left_status = if !st.status_msg.is_empty() {
            st.status_msg.to_string()
        } else {
            vexel_i18n::tf(
                "taskmgr.status_summary",
                &[
                    ("procs", &st.snapshot.total_procs.to_string()),
                    ("threads", &st.snapshot.total_threads.to_string()),
                    ("load", &st.snapshot.load_avg),
                    ("uptime", &st.snapshot.uptime_str),
                ],
            )
        };
        let hint = match st.tab {
            TaskMgrTab::Processes => vexel_i18n::t("taskmgr.hint_processes"),
            TaskMgrTab::Performance => vexel_i18n::t("taskmgr.hint_performance"),
            TaskMgrTab::VexelDe => vexel_i18n::t("taskmgr.hint_vexel"),
            TaskMgrTab::Services => vexel_i18n::t("taskmgr.hint_services"),
        };
        let hint_w = text.measure_width(
            &hint,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                ..Default::default()
            },
        ) + 18.0 * s;

        let left_max = (w - hint_w - 24.0 * s).max(120.0);
        text.draw_text(
            canvas,
            &left_status,
            (12.0 * s) as i32,
            sy as i32,
            left_max as i32,
            status_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.5 * s,
                color: if !st.status_msg.is_empty() {
                    c_accent
                } else {
                    c_text_sec
                },
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        if w > hint_w + 180.0 * s {
            text.draw_text(
                canvas,
                &hint,
                (w - hint_w - 10.0 * s) as i32,
                sy as i32,
                hint_w as i32,
                status_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
        }

        // 4. Signal confirmation modal (SIGKILL, or any signal to a session process)
        if let Some(c) = st.confirm_kill {
            let pid = c.pid.to_string();
            let (title, msg, ok_lbl) = if c.session_critical {
                (
                    vexel_i18n::t("ux.confirm_session_title"),
                    vexel_i18n::tf(
                        "ux.confirm_session_msg",
                        &[("name", c.name), ("pid", &pid), ("signal", c.signal)],
                    ),
                    vexel_i18n::t("ux.btn_end_session"),
                )
            } else {
                (
                    vexel_i18n::t("ux.confirm_kill_title"),
                    vexel_i18n::tf("ux.confirm_kill_msg", &[("name", c.name), ("pid", &pid)]),
                    vexel_i18n::t("ux.btn_kill"),
                )
            };
            let cancel_lbl = vexel_i18n::t("ux.btn_cancel");
            let rects = draw_confirm_modal(
                canvas,
                text,
                w,
                h,
                s,
                st.theme,
                &title,
                &msg,
                &ok_lbl,
                &cancel_lbl,
                true,
                self.hovered_confirm == Some(true),
                self.hovered_confirm == Some(false),
            );
            c.focus.draw(canvas, rects.0, rects.1, s, st.theme);
            self.confirm_rects = Some(rects);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_processes_tab(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        w: f32,
        body_y: f32,
        body_h: f32,
        st: &RenderState<'_>,
        filter_input: &mut TextInput,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        _c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_warn: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        // Toolbar (Filter + Action buttons)
        let tb_h = (TOOLBAR_H * s).round();
        canvas.fill_rect_fast(0, body_y as i32, w as i32, tb_h as i32, c_bg);
        canvas.fill_rect_fast(0, (body_y + tb_h) as i32 - 1, w as i32, 1, c_border);

        let pad = 12.0 * s;
        let btn_h = 26.0 * s;
        let btn_y = body_y + (tb_h - btn_h) * 0.5;

        let selected_proc = st
            .selected_pid
            .and_then(|pid| st.snapshot.processes.iter().find(|p| p.pid == pid));
        let has_sel = selected_proc.is_some();
        let is_stopped = selected_proc.map(|p| p.state == 'T').unwrap_or(false);

        // Action buttons aligned right
        let pause_label = if is_stopped {
            vexel_i18n::t("taskmgr.btn_resume")
        } else {
            vexel_i18n::t("taskmgr.btn_pause")
        };
        let btns = [
            (
                TaskMgrHit::BtnKill,
                vexel_i18n::t("taskmgr.btn_kill"),
                76.0 * s,
                true,
            ),
            (
                TaskMgrHit::BtnTerminate,
                vexel_i18n::t("taskmgr.btn_terminate"),
                84.0 * s,
                false,
            ),
            (TaskMgrHit::BtnPauseResume, pause_label, 86.0 * s, false),
        ];

        let mut bx = w - pad;
        for (hit, label, bw, danger) in btns {
            bx -= bw;
            let hovered = st.hovered == Some(hit);
            let bg = if !has_sel {
                c_surface.with_alpha(110)
            } else if danger {
                if hovered {
                    c_err.with_alpha(200)
                } else {
                    c_err.with_alpha(115)
                }
            } else if hovered {
                c_accent.with_alpha(95)
            } else {
                c_surface
            };
            let border = if has_sel && danger {
                c_err
            } else if has_sel && hovered {
                c_accent
            } else {
                c_border
            };
            let fg = if !has_sel {
                c_muted
            } else if danger {
                Color::WHITE
            } else {
                c_text
            };

            canvas.fill_rounded_rect(bx, btn_y, bw, btn_h, 5.0 * s, bg);
            canvas.stroke_rounded_rect(bx, btn_y, bw, btn_h, 5.0 * s, 1.0, border);
            text.draw_text(
                canvas,
                &label,
                bx as i32,
                btn_y as i32,
                bw as i32,
                btn_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: has_sel,
                    color: fg,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            if has_sel {
                self.push_hit(bx, btn_y, bw, btn_h, hit);
            }
            bx -= 6.0 * s;
        }

        // Filter search box on left (powered by TextInput)
        let filter_w = (bx - pad - 8.0 * s).clamp(140.0 * s, 380.0 * s);
        let filter_ph = vexel_i18n::t("taskmgr.filter_placeholder");
        filter_input.focused = st.filter_focused;
        let draw_res = filter_input.render(
            canvas,
            text,
            pad,
            btn_y,
            filter_w,
            btn_h,
            s,
            st.theme,
            &filter_ph,
            12.0 * s,
            None,
        );
        self.filter_input_draw = Some(draw_res);
        self.push_hit(pad, btn_y, filter_w, btn_h, TaskMgrHit::FilterBox);
        if let Some(act_r) = draw_res.action_rect {
            self.push_hit(act_r.x, act_r.y, act_r.w, act_r.h, TaskMgrHit::FilterClear);
        }

        // Column header
        let hdr_y = body_y + tb_h;
        let hdr_h = (HEADER_H * s).round();
        canvas.fill_rect_fast(0, hdr_y as i32, w as i32, hdr_h as i32, c_surface);
        canvas.fill_rect_fast(0, (hdr_y + hdr_h) as i32 - 1, w as i32, 1, c_border);

        let sb_w = 10.0 * s;
        let table_w = (w - sb_w).max(320.0);
        let col_name_w = (table_w * 0.24).clamp(140.0 * s, 260.0 * s);
        let col_pid_w = 68.0 * s;
        let col_cpu_w = 78.0 * s;
        let col_mem_w = 96.0 * s;
        let col_st_w = 40.0 * s;
        let col_cmd_w =
            (table_w - col_name_w - col_pid_w - col_cpu_w - col_mem_w - col_st_w - 16.0 * s)
                .max(60.0);

        let cols = [
            (
                Some(ProcSortCol::Name),
                vexel_i18n::t("taskmgr.col_process"),
                12.0 * s,
                col_name_w,
                TextAlign::Left,
            ),
            (
                Some(ProcSortCol::Pid),
                vexel_i18n::t("taskmgr.col_pid"),
                12.0 * s + col_name_w,
                col_pid_w,
                TextAlign::Right,
            ),
            (
                Some(ProcSortCol::Cpu),
                vexel_i18n::t("taskmgr.col_cpu"),
                12.0 * s + col_name_w + col_pid_w,
                col_cpu_w,
                TextAlign::Right,
            ),
            (
                Some(ProcSortCol::Mem),
                vexel_i18n::t("taskmgr.col_memory"),
                12.0 * s + col_name_w + col_pid_w + col_cpu_w,
                col_mem_w,
                TextAlign::Right,
            ),
            (
                Some(ProcSortCol::State),
                vexel_i18n::t("taskmgr.col_state"),
                12.0 * s + col_name_w + col_pid_w + col_cpu_w + col_mem_w,
                col_st_w,
                TextAlign::Center,
            ),
            (
                None,
                vexel_i18n::t("taskmgr.col_command"),
                12.0 * s + col_name_w + col_pid_w + col_cpu_w + col_mem_w + col_st_w + 6.0 * s,
                col_cmd_w,
                TextAlign::Left,
            ),
        ];

        for (sort_id, label, cx, cw, align) in cols {
            let is_sorted = sort_id == Some(st.sort_col);
            let hovered = sort_id
                .map(|id| st.hovered == Some(TaskMgrHit::SortCol(id)))
                .unwrap_or(false);
            if hovered {
                canvas.fill_rect_fast(
                    cx as i32,
                    hdr_y as i32,
                    cw as i32,
                    hdr_h as i32,
                    c_accent.with_alpha(28),
                );
            }
            let title = if is_sorted {
                if st.sort_asc {
                    format!("{label} ▲")
                } else {
                    format!("{label} ▼")
                }
            } else {
                label.to_string()
            };
            text.draw_text(
                canvas,
                &title,
                (cx + 4.0 * s) as i32,
                hdr_y as i32,
                (cw - 8.0 * s) as i32,
                hdr_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: true,
                    color: if is_sorted { c_accent } else { c_text_sec },
                    align,
                    ..Default::default()
                },
            );
            if let Some(id) = sort_id {
                self.push_hit(cx, hdr_y, cw, hdr_h, TaskMgrHit::SortCol(id));
            }
        }

        // Scrollable process rows
        let list_y = hdr_y + hdr_h;
        let list_h = (body_h - tb_h - hdr_h).max(20.0);
        let row_h = (ROW_H * s).round();
        let vis = ((list_h / row_h).floor() as usize).max(1);
        self.visible_rows = vis;

        let procs = &st.snapshot.processes;
        let total = procs.len();
        let start = st.scroll_row.min(total.saturating_sub(vis));
        let end = (start + vis).min(total);

        for (i, proc_e) in procs[start..end].iter().enumerate() {
            let ry = list_y + i as f32 * row_h;
            let selected = st.selected_pid == Some(proc_e.pid);
            let hovered = st.hovered == Some(TaskMgrHit::ProcRow(proc_e.pid));
            let is_vexel = proc_e.is_vexel();

            let row_bg = if selected {
                c_accent.with_alpha(64)
            } else if hovered {
                c_surface.with_alpha(180)
            } else if i % 2 == 1 {
                c_surface.with_alpha(68)
            } else {
                Color::rgba(0, 0, 0, 0)
            };
            if row_bg.a > 0 {
                canvas.fill_rect_fast(0, ry as i32, table_w as i32, row_h as i32, row_bg);
            }
            if selected {
                canvas.fill_rect_fast(0, ry as i32, (3.0 * s) as i32, row_h as i32, c_accent);
            } else if is_vexel {
                canvas.fill_rect_fast(0, ry as i32, (2.0 * s) as i32, row_h as i32, c_ok);
            }

            // Name (+ subtle dot for vexel-*)
            let name_x = 12.0 * s;
            let name_color = if is_vexel { c_ok } else { c_text };
            text.draw_text(
                canvas,
                &proc_e.name,
                (name_x + 4.0 * s) as i32,
                ry as i32,
                (col_name_w - 8.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: is_vexel || selected,
                    color: name_color,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            // PID
            let pid_x = name_x + col_name_w;
            text.draw_text(
                canvas,
                &proc_e.pid.to_string(),
                (pid_x + 4.0 * s) as i32,
                ry as i32,
                (col_pid_w - 8.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    color: c_text_sec,
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );

            // CPU %
            let cpu_x = pid_x + col_pid_w;
            let cpu_col = if proc_e.cpu_pct >= 50.0 {
                c_err
            } else if proc_e.cpu_pct >= 15.0 {
                c_warn
            } else if proc_e.cpu_pct >= 0.5 {
                c_accent
            } else {
                c_muted
            };
            text.draw_text(
                canvas,
                &format!("{}%", format_decimal(proc_e.cpu_pct.into(), 1)),
                (cpu_x + 4.0 * s) as i32,
                ry as i32,
                (col_cpu_w - 8.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: proc_e.cpu_pct >= 10.0,
                    color: cpu_col,
                    align: TextAlign::Right,
                },
            );

            // Memory (PSS for vexel-*, RSS otherwise)
            let mem_x = cpu_x + col_cpu_w;
            let mem_str = if proc_e.pss_kib.is_some() {
                format!("{}*", format_kib(proc_e.display_mem_kib()))
            } else {
                format_kib(proc_e.rss_kib)
            };
            text.draw_text(
                canvas,
                &mem_str,
                (mem_x + 4.0 * s) as i32,
                ry as i32,
                (col_mem_w - 8.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    color: if is_vexel { c_ok } else { c_text },
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );

            // State
            let st_x = mem_x + col_mem_w;
            let st_col = match proc_e.state {
                'R' => c_ok,
                'T' => c_warn,
                'Z' => c_err,
                _ => c_muted,
            };
            text.draw_text(
                canvas,
                &proc_e.state.to_string(),
                st_x as i32,
                ry as i32,
                col_st_w as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: proc_e.state == 'R' || proc_e.state == 'T',
                    color: st_col,
                    align: TextAlign::Center,
                },
            );

            // Command line (shorten `/nix/store/<hash>-` prefixes so binaries & args are readable)
            let cmd_x = st_x + col_st_w + 6.0 * s;
            let cmd_disp = shorten_nix_cmdline(&proc_e.cmdline);
            text.draw_text(
                canvas,
                &cmd_disp,
                cmd_x as i32,
                ry as i32,
                (col_cmd_w - 6.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            self.push_hit(0.0, ry, table_w, row_h, TaskMgrHit::ProcRow(proc_e.pid));
        }

        // Interactive Scrollbar
        if total > vis {
            let sw = 6.0 * s;
            let sx = w - sw - 2.0 * s;
            if let Some(sb) = ScrollbarMetrics::compute(
                sx,
                list_y + 2.0 * s,
                sw,
                (list_h - 4.0 * s).max(20.0),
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
                self.scrollbar = Some(sb);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_performance_tab(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        w: f32,
        body_y: f32,
        body_h: f32,
        st: &RenderState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_warn: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let pad = 14.0 * s;
        let gap = 12.0 * s;

        let top_cards_h = (body_h * 0.44).clamp(150.0 * s, 250.0 * s);
        let card_w = (w - pad * 2.0 - gap) * 0.5;

        // Card 1: CPU 60s Live Graph
        let cpu_x = pad;
        let cpu_y = body_y + pad;
        canvas.fill_rounded_rect(cpu_x, cpu_y, card_w, top_cards_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(cpu_x, cpu_y, card_w, top_cards_h, 8.0 * s, 1.0, c_border);

        let cpu_hdr = vexel_i18n::t("taskmgr.cpu_usage");
        text.draw_text(
            canvas,
            &cpu_hdr,
            (cpu_x + 12.0 * s) as i32,
            (cpu_y + 8.0 * s) as i32,
            (card_w * 0.6) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text(
            canvas,
            &format!("{}%", format_decimal(st.snapshot.cpu_total_pct.into(), 1)),
            (cpu_x + card_w * 0.55) as i32,
            (cpu_y + 6.0 * s) as i32,
            (card_w * 0.45 - 12.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 18.0 * s,
                bold: true,
                color: c_accent,
                align: TextAlign::Right,
            },
        );
        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "taskmgr.cpu_cores_history",
                &[("cores", &st.snapshot.per_core_pct.len().to_string())],
            ),
            (cpu_x + 12.0 * s) as i32,
            (cpu_y + 28.0 * s) as i32,
            (card_w - 24.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        draw_history_graph(
            canvas,
            cpu_x + 12.0 * s,
            cpu_y + 50.0 * s,
            card_w - 24.0 * s,
            top_cards_h - 62.0 * s,
            &st.snapshot.cpu_history,
            c_accent,
            c_border,
        );

        // Card 2: RAM 60s Live Graph
        let ram_x = pad + card_w + gap;
        let ram_y = cpu_y;
        canvas.fill_rounded_rect(ram_x, ram_y, card_w, top_cards_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(ram_x, ram_y, card_w, top_cards_h, 8.0 * s, 1.0, c_border);

        let ram_pct = if st.snapshot.mem_total_kib > 0 {
            (st.snapshot.mem_used_kib as f32 / st.snapshot.mem_total_kib as f32) * 100.0
        } else {
            0.0
        };
        let ram_hdr = vexel_i18n::t("taskmgr.ram_title");
        text.draw_text(
            canvas,
            &ram_hdr,
            (ram_x + 12.0 * s) as i32,
            (ram_y + 8.0 * s) as i32,
            (card_w * 0.6) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text(
            canvas,
            &format!("{}%", format_decimal(ram_pct.into(), 1)),
            (ram_x + card_w * 0.55) as i32,
            (ram_y + 6.0 * s) as i32,
            (card_w * 0.45 - 12.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 18.0 * s,
                bold: true,
                color: c_ok,
                align: TextAlign::Right,
            },
        );
        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "taskmgr.ram_detail",
                &[
                    ("used", &format_kib(st.snapshot.mem_used_kib)),
                    ("total", &format_kib(st.snapshot.mem_total_kib)),
                    ("cache", &format_kib(st.snapshot.mem_cached_kib)),
                    ("swap_used", &format_kib(st.snapshot.swap_used_kib)),
                    ("swap_total", &format_kib(st.snapshot.swap_total_kib)),
                ],
            ),
            (ram_x + 12.0 * s) as i32,
            (ram_y + 28.0 * s) as i32,
            (card_w - 24.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        draw_history_graph(
            canvas,
            ram_x + 12.0 * s,
            ram_y + 50.0 * s,
            card_w - 24.0 * s,
            top_cards_h - 62.0 * s,
            &st.snapshot.mem_history,
            c_ok,
            c_border,
        );

        // Middle Card: Per-Core CPU Grid
        let info_h = 54.0 * s;
        let cores_y = cpu_y + top_cards_h + gap;
        let cores_h = (body_y + body_h - cores_y - info_h - gap - pad).max(76.0 * s);
        let full_w = w - pad * 2.0;

        canvas.fill_rounded_rect(pad, cores_y, full_w, cores_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(pad, cores_y, full_w, cores_h, 8.0 * s, 1.0, c_border);

        let cores_hdr = vexel_i18n::t("taskmgr.cpu_cores_live");
        text.draw_text(
            canvas,
            &cores_hdr,
            (pad + 12.0 * s) as i32,
            (cores_y + 8.0 * s) as i32,
            (220.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let cores = &st.snapshot.per_core_pct;
        if !cores.is_empty() {
            let n = cores.len();
            let cols = if n <= 4 {
                n
            } else if n <= 8 {
                4
            } else if n <= 16 {
                8
            } else {
                // Support 20/24/32-thread bare-metal CPUs cleanly without vertical overflow
                n.div_ceil(4).clamp(8, 12)
            };
            let rows = n.div_ceil(cols);
            let gx0 = pad + 12.0 * s;
            let gy0 = cores_y + 30.0 * s;
            let gw = full_w - 24.0 * s;
            let gh = (cores_h - 40.0 * s).max(24.0 * s);
            let cell_gap = (5.0 * s).min(gh / (rows as f32 * 4.0).max(1.0));
            let cw = ((gw - cell_gap * (cols.saturating_sub(1)) as f32) / cols as f32).max(18.0);
            let ch = ((gh - cell_gap * (rows.saturating_sub(1)) as f32) / rows as f32).max(12.0);

            for (idx, &pct) in cores.iter().enumerate() {
                let r = idx / cols;
                let c = idx % cols;
                let cx = gx0 + c as f32 * (cw + cell_gap);
                let cy = gy0 + r as f32 * (ch + cell_gap);

                let bar_col = if pct >= 85.0 {
                    c_err
                } else if pct >= 55.0 {
                    c_warn
                } else {
                    c_accent
                };

                canvas.fill_rounded_rect(cx, cy, cw, ch, 4.0 * s, c_border.with_alpha(70));
                let fill_w = (cw * (pct / 100.0).clamp(0.0, 1.0)).round();
                if fill_w > 1.0 {
                    canvas.fill_rounded_rect(cx, cy, fill_w, ch, 4.0 * s, bar_col.with_alpha(120));
                }
                canvas.stroke_rounded_rect(cx, cy, cw, ch, 4.0 * s, 1.0, c_border);

                text.draw_text(
                    canvas,
                    &format!("C{idx}"),
                    (cx + 6.0 * s) as i32,
                    cy as i32,
                    (cw * 0.45) as i32,
                    ch as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text.draw_text(
                    canvas,
                    &format!("{:.0}%", pct),
                    (cx + cw * 0.4) as i32,
                    cy as i32,
                    (cw * 0.6 - 6.0 * s) as i32,
                    ch as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Right,
                    },
                );
            }
        }

        // Bottom System Info Strip
        let info_y = cores_y + cores_h + gap;
        if info_y + info_h <= body_y + body_h {
            canvas.fill_rounded_rect(pad, info_y, full_w, info_h, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(pad, info_y, full_w, info_h, 8.0 * s, 1.0, c_border);

            let items = [
                (
                    vexel_i18n::t("taskmgr.info_kernel"),
                    st.snapshot.kernel_str.as_str(),
                ),
                (
                    vexel_i18n::t("taskmgr.info_uptime"),
                    st.snapshot.uptime_str.as_str(),
                ),
                (
                    vexel_i18n::t("taskmgr.info_load"),
                    st.snapshot.load_avg.as_str(),
                ),
            ];
            let seg_w = full_w / 4.0;
            for (i, (k, v)) in items.iter().enumerate() {
                let ix = pad + 14.0 * s + i as f32 * seg_w;
                text.draw_text(
                    canvas,
                    k,
                    ix as i32,
                    (info_y + 7.0 * s) as i32,
                    (seg_w - 16.0 * s) as i32,
                    (16.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * s,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text.draw_text(
                    canvas,
                    v,
                    ix as i32,
                    (info_y + 25.0 * s) as i32,
                    (seg_w - 16.0 * s) as i32,
                    (20.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.5 * s,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                    },
                );
            }
            let proc_str = format!(
                "{} / {} Thr",
                st.snapshot.total_procs, st.snapshot.total_threads
            );
            let ix = pad + 14.0 * s + 3.0 * seg_w;
            let pt_hdr = vexel_i18n::t("taskmgr.info_procs_threads");
            text.draw_text(
                canvas,
                &pt_hdr,
                ix as i32,
                (info_y + 7.0 * s) as i32,
                (seg_w - 20.0 * s) as i32,
                (16.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 10.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            text.draw_text(
                canvas,
                &proc_str,
                ix as i32,
                (info_y + 25.0 * s) as i32,
                (seg_w - 20.0 * s) as i32,
                (20.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                },
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_vexel_tab(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        w: f32,
        body_y: f32,
        body_h: f32,
        st: &RenderState<'_>,
        _c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_warn: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let pad = 14.0 * s;

        let vexel_procs: Vec<&ProcEntry> = st
            .snapshot
            .processes
            .iter()
            .filter(|p| p.is_vexel())
            .collect();
        let core_procs: Vec<&ProcEntry> = vexel_procs
            .iter()
            .copied()
            .filter(|p| p.is_vexel_core())
            .collect();
        let core_pss_kib: u64 = core_procs.iter().map(|p| p.display_mem_kib()).sum();
        let total_pss_kib: u64 = vexel_procs.iter().map(|p| p.display_mem_kib()).sum();
        let total_rss_kib: u64 = vexel_procs.iter().map(|p| p.rss_kib).sum();
        // max(0.0): an empty f32 sum is -0.0, which formats as "-0.0%"
        let total_cpu: f32 = vexel_procs.iter().map(|p| p.cpu_pct).sum::<f32>().max(0.0);
        // Evaluate the 50 MiB core-DE budget against core daemons (`wm + shell + polkit`)
        // when present so opening user apps (including Task Manager itself) does not distort it.
        let budget_measured_mib = if core_pss_kib > 0 {
            core_pss_kib as f64 / 1024.0
        } else {
            total_pss_kib as f64 / 1024.0
        };
        let total_pss_mib = total_pss_kib as f64 / 1024.0;
        let budget_mib = 50.0_f64;

        let budget_col = if budget_measured_mib <= budget_mib {
            c_ok
        } else if budget_measured_mib <= 80.0 {
            c_warn
        } else {
            c_err
        };

        // Hero Budget Card
        let card_h = 108.0 * s;
        let card_w = w - pad * 2.0;
        let card_y = body_y + pad;

        canvas.fill_rounded_rect(pad, card_y, card_w, card_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(pad, card_y, card_w, card_h, 8.0 * s, 1.0, c_border);

        let budget_title = vexel_i18n::t("taskmgr.vexel_budget_title");
        text.draw_text(
            canvas,
            &budget_title,
            (pad + 14.0 * s) as i32,
            (card_y + 10.0 * s) as i32,
            (card_w * 0.72) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let badge = if budget_measured_mib <= budget_mib {
            vexel_i18n::t("taskmgr.budget_ok")
        } else {
            vexel_i18n::t("taskmgr.budget_over")
        };
        let badge_w = 152.0 * s;
        let bx = pad + card_w - badge_w - 14.0 * s;
        canvas.fill_rounded_rect(
            bx,
            card_y + 10.0 * s,
            badge_w,
            22.0 * s,
            5.0 * s,
            budget_col.with_alpha(48),
        );
        canvas.stroke_rounded_rect(
            bx,
            card_y + 10.0 * s,
            badge_w,
            22.0 * s,
            5.0 * s,
            1.0,
            budget_col,
        );
        text.draw_text(
            canvas,
            &badge,
            bx as i32,
            (card_y + 10.0 * s) as i32,
            badge_w as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.5 * s,
                bold: true,
                color: budget_col,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let summary_line = if core_pss_kib > 0 && core_pss_kib != total_pss_kib {
            vexel_i18n::tf(
                "taskmgr.vexel_summary_core",
                &[
                    ("core", &format_decimal(budget_measured_mib, 1)),
                    ("pss", &format_decimal(total_pss_mib, 1)),
                    ("rss", &format_kib(total_rss_kib)),
                    ("cpu", &format_decimal(total_cpu as f64, 1)),
                    ("count", &vexel_procs.len().to_string()),
                ],
            )
        } else {
            vexel_i18n::tf(
                "taskmgr.vexel_summary",
                &[
                    ("pss", &format_decimal(total_pss_mib, 1)),
                    ("rss", &format_kib(total_rss_kib)),
                    ("cpu", &format_decimal(total_cpu as f64, 1)),
                    ("count", &vexel_procs.len().to_string()),
                ],
            )
        };
        text.draw_text(
            canvas,
            &summary_line,
            (pad + 14.0 * s) as i32,
            (card_y + 36.0 * s) as i32,
            (card_w - 28.0 * s) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 12.5 * s,
                bold: true,
                color: budget_col,
                align: TextAlign::Left,
            },
        );

        // Progress bar (scale 0..100 MiB, with vertical 50 MiB target tick!)
        let bar_x = pad + 14.0 * s;
        let bar_y = card_y + 66.0 * s;
        let bar_w = card_w - 28.0 * s;
        let bar_h = 16.0 * s;
        let scale_max_mib = 100.0_f64.max(budget_measured_mib * 1.25);
        let fill_frac = (budget_measured_mib / scale_max_mib).clamp(0.0, 1.0) as f32;
        let target_frac = (budget_mib / scale_max_mib).clamp(0.0, 1.0) as f32;

        canvas.fill_rounded_rect(bar_x, bar_y, bar_w, bar_h, 5.0 * s, c_border.with_alpha(95));
        if fill_frac > 0.005 {
            canvas.fill_rounded_rect(
                bar_x,
                bar_y,
                (bar_w * fill_frac).max(8.0 * s),
                bar_h,
                5.0 * s,
                budget_col,
            );
        }
        // 50 MiB target marker
        let marker_x = bar_x + bar_w * target_frac;
        canvas.fill_rect_fast(
            marker_x as i32,
            (bar_y - 3.0 * s) as i32,
            (2.0 * s).max(1.0) as i32,
            (bar_h + 6.0 * s) as i32,
            c_text,
        );
        let target_lbl = vexel_i18n::t("taskmgr.target_50_mib");
        text.draw_text(
            canvas,
            &target_lbl,
            (marker_x - 36.0 * s) as i32,
            (bar_y + bar_h + 3.0 * s) as i32,
            (74.0 * s) as i32,
            (14.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.0 * s,
                color: c_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        // VEXEL component table
        let tbl_y = card_y + card_h + 12.0 * s;
        let hdr_h = (HEADER_H * s).round();
        canvas.fill_rect_fast(
            pad as i32,
            tbl_y as i32,
            card_w as i32,
            hdr_h as i32,
            c_surface,
        );
        canvas.fill_rect_fast(
            pad as i32,
            (tbl_y + hdr_h) as i32 - 1,
            card_w as i32,
            1,
            c_border,
        );

        let c_name = (card_w * 0.25).clamp(130.0 * s, 240.0 * s);
        let c_pid = 68.0 * s;
        let c_cpu = 74.0 * s;
        let c_pss = 98.0 * s;
        let c_rss = 98.0 * s;
        let c_thr = 64.0 * s;
        let c_cmd = (card_w - c_name - c_pid - c_cpu - c_pss - c_rss - c_thr - 12.0 * s).max(40.0);

        let headers = [
            (
                vexel_i18n::t("taskmgr.col_component"),
                pad + 8.0 * s,
                c_name,
                TextAlign::Left,
            ),
            (
                vexel_i18n::t("taskmgr.col_pid"),
                pad + 8.0 * s + c_name,
                c_pid,
                TextAlign::Right,
            ),
            (
                vexel_i18n::t("taskmgr.col_cpu"),
                pad + 8.0 * s + c_name + c_pid,
                c_cpu,
                TextAlign::Right,
            ),
            (
                vexel_i18n::t("taskmgr.col_pss"),
                pad + 8.0 * s + c_name + c_pid + c_cpu,
                c_pss,
                TextAlign::Right,
            ),
            (
                vexel_i18n::t("taskmgr.col_rss"),
                pad + 8.0 * s + c_name + c_pid + c_cpu + c_pss,
                c_rss,
                TextAlign::Right,
            ),
            (
                vexel_i18n::t("taskmgr.col_threads"),
                pad + 8.0 * s + c_name + c_pid + c_cpu + c_pss + c_rss,
                c_thr,
                TextAlign::Right,
            ),
            (
                vexel_i18n::t("taskmgr.col_command"),
                pad + 16.0 * s + c_name + c_pid + c_cpu + c_pss + c_rss + c_thr,
                c_cmd,
                TextAlign::Left,
            ),
        ];
        for (lbl, hx, hw, align) in headers {
            text.draw_text(
                canvas,
                &lbl,
                hx as i32,
                tbl_y as i32,
                hw as i32,
                hdr_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: true,
                    color: c_text_sec,
                    align,
                    ..Default::default()
                },
            );
        }

        let row_h = (ROW_H * s).round();
        let list_y = tbl_y + hdr_h;
        let list_h = (body_y + body_h - list_y).max(20.0);
        let max_rows = ((list_h / row_h).floor() as usize).max(1);
        self.visible_rows = max_rows;

        let v_total = vexel_procs.len();
        let v_start = st.scroll_row.min(v_total.saturating_sub(max_rows));
        for (i, proc_e) in vexel_procs.iter().skip(v_start).take(max_rows).enumerate() {
            let ry = list_y + i as f32 * row_h;
            let selected = st.selected_pid == Some(proc_e.pid);
            let hovered = st.hovered == Some(TaskMgrHit::ProcRow(proc_e.pid));
            let row_bg = if selected {
                c_accent.with_alpha(64)
            } else if hovered {
                c_surface.with_alpha(180)
            } else if i % 2 == 1 {
                c_surface.with_alpha(64)
            } else {
                Color::rgba(0, 0, 0, 0)
            };
            if row_bg.a > 0 {
                canvas.fill_rect_fast(pad as i32, ry as i32, card_w as i32, row_h as i32, row_bg);
            }

            let mut x = pad + 8.0 * s;
            text.draw_text(
                canvas,
                &proc_e.name,
                x as i32,
                ry as i32,
                c_name as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: true,
                    color: c_ok,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            x += c_name;
            text.draw_text(
                canvas,
                &proc_e.pid.to_string(),
                x as i32,
                ry as i32,
                c_pid as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    color: c_text_sec,
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            x += c_pid;
            text.draw_text(
                canvas,
                &format!("{}%", format_decimal(proc_e.cpu_pct.into(), 1)),
                x as i32,
                ry as i32,
                c_cpu as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    color: if proc_e.cpu_pct >= 5.0 {
                        c_accent
                    } else {
                        c_muted
                    },
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            x += c_cpu;
            text.draw_text(
                canvas,
                &format_kib(proc_e.display_mem_kib()),
                x as i32,
                ry as i32,
                c_pss as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Right,
                },
            );
            x += c_pss;
            text.draw_text(
                canvas,
                &format_kib(proc_e.rss_kib),
                x as i32,
                ry as i32,
                c_rss as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    color: c_text_sec,
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            x += c_rss;
            text.draw_text(
                canvas,
                &proc_e.threads.to_string(),
                x as i32,
                ry as i32,
                c_thr as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    color: c_muted,
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            x += c_thr + 8.0 * s;
            let cmd_disp = shorten_nix_cmdline(&proc_e.cmdline);
            text.draw_text(
                canvas,
                &cmd_disp,
                x as i32,
                ry as i32,
                c_cmd as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            self.push_hit(pad, ry, card_w, row_h, TaskMgrHit::ProcRow(proc_e.pid));
        }

        if v_total > max_rows {
            let sw = 6.0 * s;
            let sx = w - sw - 2.0 * s;
            if let Some(sb) = ScrollbarMetrics::compute(
                sx,
                list_y + 2.0 * s,
                sw,
                (list_h - 4.0 * s).max(20.0),
                v_total,
                max_rows,
                v_start,
                24.0 * s,
            ) {
                sb.render(
                    canvas,
                    self.hovered_scrollbar,
                    st.dragging_scrollbar,
                    st.theme,
                );
                self.scrollbar = Some(sb);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_services_tab(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        w: f32,
        y0: f32,
        h: f32,
        st: &RenderState<'_>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        _c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_warn: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let tb_h = (TOOLBAR_H * s).round();
        canvas.fill_rect_fast(0, y0 as i32, w as i32, tb_h as i32, c_surface);
        canvas.fill_rect_fast(0, (y0 + tb_h) as i32 - 1, w as i32, 1, c_border);

        let pad = 12.0 * s;
        let btn_h = 26.0 * s;
        let btn_y = y0 + (tb_h - btn_h) * 0.5;
        let mut bx = pad;
        let has_sel =
            !st.service_busy && st.selected_service.is_some_and(|i| i < st.services.len());

        let buttons: [(TaskMgrHit, String, Color, bool); 4] = [
            (
                TaskMgrHit::SvcStart,
                vexel_i18n::t("taskmgr.svc_start"),
                c_ok,
                has_sel,
            ),
            (
                TaskMgrHit::SvcStop,
                vexel_i18n::t("taskmgr.svc_stop"),
                c_err,
                has_sel,
            ),
            (
                TaskMgrHit::SvcRestart,
                vexel_i18n::t("taskmgr.svc_restart"),
                c_warn,
                has_sel,
            ),
            (
                TaskMgrHit::SvcRefresh,
                vexel_i18n::t("taskmgr.svc_refresh"),
                c_accent,
                !st.service_busy,
            ),
        ];
        for (hit, lbl, col, enabled) in buttons {
            let bw = (text.measure_width(
                &lbl,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: true,
                    ..Default::default()
                },
            ) + 24.0 * s)
                .max(76.0 * s);
            let hov = st.hovered == Some(hit);
            let bg = if !enabled {
                c_bg
            } else if hov {
                col.with_alpha(64)
            } else {
                col.with_alpha(30)
            };
            canvas.fill_rounded_rect(bx, btn_y, bw, btn_h, 6.0 * s, bg);
            canvas.stroke_rounded_rect(
                bx,
                btn_y,
                bw,
                btn_h,
                6.0 * s,
                1.0,
                if enabled {
                    col.with_alpha(150)
                } else {
                    c_border
                },
            );
            text.draw_text(
                canvas,
                &lbl,
                bx as i32,
                btn_y as i32,
                bw as i32,
                btn_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: true,
                    color: if enabled { col } else { c_muted },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            if enabled {
                self.push_hit(bx, btn_y, bw, btn_h, hit);
            }
            bx += bw + 8.0 * s;
        }

        // Right counter
        let active_cnt = st.services.iter().filter(|u| u.active == "active").count();
        let failed_cnt = st.services.iter().filter(|u| u.active == "failed").count();
        let summary = vexel_i18n::tf(
            "taskmgr.svc_summary",
            &[
                ("total", &st.services.len().to_string()),
                ("active", &active_cnt.to_string()),
                ("failed", &failed_cnt.to_string()),
            ],
        );
        text.draw_text(
            canvas,
            &summary,
            bx as i32,
            btn_y as i32,
            (w - bx - pad).max(40.0) as i32,
            btn_h as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Right,
                ..Default::default()
            },
        );

        // Table Header
        let hdr_y = y0 + tb_h;
        let hdr_h = (HEADER_H * s).round();
        canvas.fill_rect_fast(
            0,
            hdr_y as i32,
            w as i32,
            hdr_h as i32,
            c_surface.with_alpha(200),
        );
        canvas.fill_rect_fast(0, (hdr_y + hdr_h) as i32 - 1, w as i32, 1, c_border);

        let col_unit = (w * 0.34).clamp(180.0 * s, 340.0 * s);
        let col_active = 86.0 * s;
        let col_sub = 90.0 * s;
        let col_desc = (w - pad * 2.0 - col_unit - col_active - col_sub - 24.0 * s).max(80.0 * s);

        let mut hx = pad;
        for (lbl, cw) in [
            (vexel_i18n::t("taskmgr.svc_col_unit"), col_unit),
            (vexel_i18n::t("taskmgr.svc_col_status"), col_active),
            (vexel_i18n::t("taskmgr.svc_col_state"), col_sub),
            (vexel_i18n::t("taskmgr.svc_col_desc"), col_desc),
        ] {
            text.draw_text(
                canvas,
                &lbl,
                hx as i32,
                hdr_y as i32,
                cw as i32,
                hdr_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: true,
                    color: c_text_sec,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            hx += cw + 8.0 * s;
        }

        // Scrollable rows
        let rows_y = hdr_y + hdr_h;
        let rows_h = (h - tb_h - hdr_h).max(20.0);
        let row_h = (ROW_H * s).round();
        let vis = ((rows_h / row_h).floor() as usize).max(1);
        self.visible_rows = vis;

        if st.services.is_empty() {
            let empty_svc = vexel_i18n::t(if st.service_busy {
                "taskmgr.svc_loading"
            } else {
                "taskmgr.svc_empty"
            });
            text.draw_text(
                canvas,
                &empty_svc,
                pad as i32,
                (rows_y + 18.0 * s) as i32,
                (w - pad * 2.0) as i32,
                (28.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            return;
        }

        let start = st.scroll_row.min(st.services.len().saturating_sub(vis));
        for (i, svc) in st.services.iter().enumerate().skip(start).take(vis) {
            let ry = rows_y + (i - start) as f32 * row_h;
            let sel = st.selected_service == Some(i);
            let hov = st.hovered == Some(TaskMgrHit::SvcRow(i));

            let bg = if sel {
                c_accent.with_alpha(64)
            } else if hov {
                c_surface
            } else if i % 2 == 1 {
                c_surface.with_alpha(95)
            } else {
                c_bg
            };
            canvas.fill_rect_fast(0, ry as i32, w as i32, row_h as i32, bg);

            let mut rx = pad;
            text.draw_text_ellipsized(
                canvas,
                &svc.unit,
                rx as i32,
                ry as i32,
                col_unit as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: sel,
                    // Selected row uses a translucent accent tint over c_bg -> keep primary text color for crisp contrast on both dark and light themes!
                    color: c_text,
                    align: TextAlign::Left,
                },
            );
            rx += col_unit + 8.0 * s;

            let st_col = match svc.active.as_str() {
                "active" => c_ok,
                "failed" => c_err,
                "activating" | "reloading" => c_warn,
                _ => c_muted,
            };
            text.draw_text(
                canvas,
                &svc.active,
                rx as i32,
                ry as i32,
                col_active as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * s,
                    bold: true,
                    color: st_col,
                    align: TextAlign::Left,
                },
            );
            rx += col_active + 8.0 * s;

            text.draw_text(
                canvas,
                &svc.sub,
                rx as i32,
                ry as i32,
                col_sub as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    color: c_text_sec,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            rx += col_sub + 8.0 * s;

            text.draw_text(
                canvas,
                &svc.description,
                rx as i32,
                ry as i32,
                col_desc as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.push_hit(0.0, ry, w, row_h, TaskMgrHit::SvcRow(i));
        }

        if st.services.len() > vis {
            let sw = 6.0 * s;
            let sx = w - sw - 2.0 * s;
            if let Some(sb) = ScrollbarMetrics::compute(
                sx,
                rows_y + 2.0 * s,
                sw,
                (rows_h - 4.0 * s).max(20.0),
                st.services.len(),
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
                self.scrollbar = Some(sb);
            }
        }
    }
}

/// Fast CPU area + line chart using direct pixel writes (no tiny-skia path overhead per frame).
#[allow(clippy::too_many_arguments)]
fn draw_history_graph(
    canvas: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    history: &VecDeque<f32>,
    accent: Color,
    border: Color,
) {
    let x0 = x.round() as i32;
    let y0 = y.round() as i32;
    let gw = w.round() as i32;
    let gh = h.round() as i32;
    if gw <= 8 || gh <= 8 {
        return;
    }

    // Chart backdrop
    canvas.fill_rect_fast(x0, y0, gw, gh, Color::rgba(0, 0, 0, 52));

    // Horizontal grid lines at 25%, 50%, 75%
    let grid_col = border.with_alpha(90);
    for frac in [0.25_f32, 0.5, 0.75] {
        let gy = y0 + (gh as f32 * frac).round() as i32;
        canvas.fill_rect_fast(x0, gy, gw, 1, grid_col);
    }

    let n = history.len();
    if n >= 2 {
        let fill_col = accent.with_alpha(58);
        let top_col = accent;

        // Right-align actual collected samples across the 60s window so startup
        // never shows a synthetic 0% cliff before samples have arrived.
        let total_slots = (crate::metrics::HISTORY_LEN.max(n) - 1).max(1) as f32;
        let span_px = (((n - 1) as f32 / total_slots) * (gw - 1).max(1) as f32)
            .round()
            .max(1.0) as i32;
        let start_px = (gw - 1 - span_px).max(0);
        let draw_w = (gw - 1 - start_px).max(1) as f32;

        let mut prev_py: Option<i32> = None;
        for px in start_px..gw {
            let t = ((px - start_px) as f32 / draw_w) * (n - 1) as f32;
            let idx = (t.floor() as usize).min(n - 2);
            let frac = t - idx as f32;
            let v0 = history[idx].clamp(0.0, 100.0);
            let v1 = history[idx + 1].clamp(0.0, 100.0);
            let val = v0 + (v1 - v0) * frac;

            let py = y0 + gh - 1 - ((val / 100.0) * (gh - 2) as f32).round() as i32;
            let fill_h = (y0 + gh - py).max(0);
            if fill_h > 0 {
                canvas.fill_rect_fast(x0 + px, py, 1, fill_h, fill_col);
            }
            // Crisp 2px connected line top
            let (ly0, ly1) = if let Some(prev) = prev_py {
                (prev.min(py), prev.max(py) + 1)
            } else {
                (py, py + 2)
            };
            canvas.fill_rect_fast(x0 + px, ly0, 1, (ly1 - ly0).max(2), top_col);
            prev_py = Some(py);
        }
    } else if n == 1 {
        let val = history[0].clamp(0.0, 100.0);
        let py = y0 + gh - 1 - ((val / 100.0) * (gh - 2) as f32).round() as i32;
        let fill_h = (y0 + gh - py).max(0);
        if fill_h > 0 {
            canvas.fill_rect_fast(x0 + gw - 2, py, 2, fill_h, accent.with_alpha(58));
        }
        canvas.fill_rect_fast(x0 + gw - 2, py, 2, 2, accent);
    }

    // Subtle chart frame
    canvas.fill_rect_fast(x0, y0, gw, 1, border);
    canvas.fill_rect_fast(x0, y0 + gh - 1, gw, 1, border);
    canvas.fill_rect_fast(x0, y0, 1, gh, border);
    canvas.fill_rect_fast(x0 + gw - 1, y0, 1, gh, border);
}

/// Shortens `/nix/store/<32-char-hash>-<pkg>/bin/<exe>` prefixes in command lines so the
/// actual executable name and flags remain visible in the Command column on NixOS.
fn shorten_nix_cmdline(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for (idx, tok) in raw.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if let Some(rest) = tok.strip_prefix("/nix/store/") {
            if let Some((_, after_hash)) = rest.split_once('-') {
                // For the executable itself (idx == 0), prefer `bin/exe` or bare `exe`
                if idx == 0 {
                    if let Some((_, bin_tail)) = after_hash.split_once("/bin/") {
                        let clean = bin_tail
                            .strip_prefix('.')
                            .and_then(|s| s.strip_suffix("-wrapped"))
                            .unwrap_or(bin_tail);
                        out.push_str(clean);
                        continue;
                    }
                    if let Some((_, libexec_tail)) = after_hash.split_once("/libexec/") {
                        out.push_str(libexec_tail);
                        continue;
                    }
                }
                out.push_str(after_hash);
                continue;
            }
        } else if idx == 0 {
            if let Some(base) = tok.strip_prefix("/run/current-system/sw/bin/") {
                out.push_str(base);
                continue;
            }
        }
        out.push_str(tok);
    }
    if out.is_empty() {
        raw.to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_never_scroll_past_the_last_full_page() {
        let theme: Theme =
            toml::from_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let services: Vec<UserServiceInfo> = (0..60)
            .map(|i| UserServiceInfo {
                unit: format!("{i}.service"),
                load: "loaded".into(),
                active: "active".into(),
                sub: "running".into(),
                description: String::new(),
            })
            .collect();
        let snapshot =
            crate::metrics::MetricsSampler::new().sample(ProcSortCol::Cpu, false, "", false);
        let mut state = RenderState {
            theme: &theme,
            tab: TaskMgrTab::Services,
            snapshot: &snapshot,
            sort_col: ProcSortCol::Cpu,
            sort_asc: false,
            filter_focused: false,
            paused_refresh: false,
            dragging_scrollbar: false,
            confirm_kill: None,
            selected_pid: None,
            services: &services,
            service_busy: false,
            selected_service: None,
            // As left behind by a much longer list.
            scroll_row: 400,
            hovered: None,
            status_msg: "",
        };
        let mut canvas = Canvas::new(900, 600).unwrap();
        let mut renderer = TaskMgrRenderer::new();
        let mut filter = TextInput::new();
        renderer.render(
            &mut canvas,
            &mut TextEngine::new(),
            1.0,
            &state,
            &mut filter,
        );
        let rows = renderer
            .hits
            .iter()
            .filter(|h| matches!(h.hit, TaskMgrHit::SvcRow(_)))
            .count();
        assert!(rows > 5);
        assert_eq!(rows, renderer.visible_rows);
        assert!(renderer
            .hits
            .iter()
            .any(|h| h.hit == TaskMgrHit::SvcRefresh));
        state.selected_service = Some(0);
        state.service_busy = true;
        renderer.render(
            &mut canvas,
            &mut TextEngine::new(),
            1.0,
            &state,
            &mut filter,
        );
        assert!(!renderer.hits.iter().any(|h| matches!(
            h.hit,
            TaskMgrHit::SvcRefresh
                | TaskMgrHit::SvcStart
                | TaskMgrHit::SvcStop
                | TaskMgrHit::SvcRestart
        )));
    }
}
