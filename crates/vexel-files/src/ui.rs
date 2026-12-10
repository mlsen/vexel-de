use std::path::PathBuf;

use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::fs_ops::{format_size, EntryKind, FileEntry, SidebarPlace, SortColumn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        let x = px.round() as i32;
        let y = py.round() as i32;
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiHit {
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
    Back,
    Forward,
    Up,
    ToggleHidden,
    ToggleDualPane,
    NewFolder,
    OpenTerminal,
    FocusPathEdit,
    Breadcrumb(PathBuf),
    Sidebar(PathBuf),
    SortBy(usize, SortColumn), // (pane_idx, col)
    PaneRow(usize, usize),     // (pane_idx, entry_idx)
    PaneArea(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    None,
    PathEdit,
    Filter,
    NewFolder,
    Rename,
}

#[derive(Debug, Clone)]
pub struct PaneView<'a> {
    pub dir: &'a PathBuf,
    pub entries: &'a [FileEntry],
    pub selected: usize,
    pub scroll: usize,
    pub sort_col: SortColumn,
    pub sort_asc: bool,
    pub filter: &'a str,
    pub error: Option<&'a str>,
}

pub struct FilesRenderer {
    pub hit_zones: Vec<(Rect, UiHit)>,
    pub hovered: Option<UiHit>,
    pub render_scale: f32,
    pub pane_rects: [Option<Rect>; 2],
    pub visible_rows_per_pane: usize,
}

impl FilesRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            hovered: None,
            render_scale: 2.0,
            pane_rects: [None, None],
            visible_rows_per_pane: 18,
        }
    }

    pub fn hit_test(&self, logical_x: f64, logical_y: f64) -> Option<UiHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in &self.hit_zones {
            if rect.contains(logical_x * s, logical_y * s) {
                return Some(hit.clone());
            }
        }
        None
    }

    pub fn pane_under(&self, logical_x: f64, logical_y: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (idx, rect) in self.pane_rects.iter().enumerate() {
            if let Some(r) = rect {
                if r.contains(logical_x * s, logical_y * s) {
                    return Some(idx);
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        tab_titles: &[String],
        active_tab: usize,
        places: &[SidebarPlace],
        panes: &[PaneView<'_>],
        active_pane: usize,
        dual_pane: bool,
        show_hidden: bool,
        can_back: bool,
        can_forward: bool,
        input_mode: InputMode,
        input_buf: &str,
        status_msg: &str,
        free_space_str: &str,
        clipboard_desc: Option<&str>,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.pane_rects = [None, None];
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = buf_scale.clamp(1.0, 3.0);

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let bar_bg = Color::from_hex_or(&theme.colors.taskbar, Color::rgba(17, 19, 25, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let warn_col = Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255));
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let info_col = Color::from_hex_or(&theme.colors.info, Color::rgba(92, 168, 246, 255));

        let is_light = theme.meta.appearance == Appearance::Light;
        let hover_bg = if is_light {
            Color::rgba(15, 23, 42, 15)
        } else {
            Color::rgba(255, 255, 255, 16)
        };
        let sel_bg = accent.with_alpha(if is_light { 42 } else { 52 });
        let row_alt = if is_light {
            Color::rgba(15, 23, 42, 6)
        } else {
            Color::rgba(255, 255, 255, 5)
        };

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let ui_sz = (theme.typography.base_size * s * 0.94).clamp(11.0, 38.0);
        let small_sz = (theme.typography.base_size * s * 0.80).clamp(10.0, 32.0);
        let mono_sz = (theme.typography.mono_size * s * 0.84).clamp(10.0, 32.0);
        let r_sm = (4.0 * s).clamp(3.0, 8.0);
        let line_t = (1.0 * s).round().max(1.0) as i32;

        canvas.clear(bg);

        // =====================================================================
        // 1. TAB BAR
        // =====================================================================
        let tab_h = (30.0 * s).round() as i32;
        canvas.fill_rect_fast(0, 0, w, tab_h, bar_bg);
        canvas.fill_rect_fast(0, tab_h - line_t, w, line_t, border);

        let mut tx = (6.0 * s).round() as i32;
        let ty = (3.0 * s).round() as i32;
        let th = (tab_h - (6.0 * s).round() as i32).max(16);
        let tgap = (4.0 * s).round() as i32;
        let plus_w = (26.0 * s).round() as i32;
        let max_tabs_r = w - plus_w - (14.0 * s).round() as i32;
        let tab_w = ((max_tabs_r - tx - tgap * (tab_titles.len().saturating_sub(1) as i32))
            / tab_titles.len().max(1) as i32)
            .clamp((100.0 * s).round() as i32, (200.0 * s).round() as i32);

        for (idx, title) in tab_titles.iter().enumerate() {
            if tx + (70.0 * s) as i32 > max_tabs_r {
                break;
            }
            let rect = Rect {
                x: tx,
                y: ty,
                w: tab_w.min(max_tabs_r - tx),
                h: th,
            };
            let active = idx == active_tab;
            if active {
                canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, r_sm, surface);
                canvas.stroke_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, r_sm, line_t as f32, border);
                let bh = (2.0 * s).round().max(2.0);
                canvas.fill_rounded_rect(rect.x as f32 + 8.0 * s, (rect.y + rect.h) as f32 - bh, (rect.w as f32 - 16.0 * s).max(8.0), bh, bh * 0.5, accent);
            } else if self.hovered == Some(UiHit::SelectTab(idx)) {
                canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, r_sm, hover_bg);
            }

            let close_w = (20.0 * s).round() as i32;
            let close_r = Rect {
                x: rect.x + rect.w - close_w - (3.0 * s).round() as i32,
                y: rect.y + (2.0 * s).round() as i32,
                w: close_w,
                h: (rect.h - (4.0 * s).round() as i32).max(12),
            };
            if self.hovered == Some(UiHit::CloseTab(idx)) {
                canvas.fill_rounded_rect(close_r.x as f32, close_r.y as f32, close_r.w as f32, close_r.h as f32, r_sm, hover_bg);
            }

            text.draw_text(
                canvas,
                title,
                rect.x + (9.0 * s).round() as i32,
                rect.y,
                (close_r.x - rect.x - (12.0 * s).round() as i32).max(16),
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: active,
                    color: if active { text_pri } else { text_sec },
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                "×",
                close_r.x,
                close_r.y,
                close_r.w,
                close_r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((close_r, UiHit::CloseTab(idx)));
            self.hit_zones.push((rect, UiHit::SelectTab(idx)));
            tx += rect.w + tgap;
        }

        let plus_r = Rect { x: tx + (2.0 * s).round() as i32, y: ty, w: plus_w, h: th };
        if self.hovered == Some(UiHit::NewTab) {
            canvas.fill_rounded_rect(plus_r.x as f32, plus_r.y as f32, plus_r.w as f32, plus_r.h as f32, r_sm, hover_bg);
        }
        text.draw_text(
            canvas,
            "+",
            plus_r.x,
            plus_r.y,
            plus_r.w,
            plus_r.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: ui_sz * 1.1,
                bold: true,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((plus_r, UiHit::NewTab));

        // =====================================================================
        // 2. TOOLBAR: Nav + Breadcrumbs + Action Buttons
        // =====================================================================
        let tb_y = tab_h;
        let tb_h = (38.0 * s).round() as i32;
        canvas.fill_rect_fast(0, tb_y, w, tb_h, surface);
        canvas.fill_rect_fast(0, tb_y + tb_h - line_t, w, line_t, border);

        let btn_h = (26.0 * s).round() as i32;
        let btn_y = tb_y + (tb_h - btn_h) / 2;
        let btn_gap = (5.0 * s).round() as i32;
        let mut lx = (8.0 * s).round() as i32;

        // Nav buttons: ← → ↑
        for (lbl, hit, enabled) in [
            ("←", UiHit::Back, can_back),
            ("→", UiHit::Forward, can_forward),
            ("↑", UiHit::Up, true),
        ] {
            let bw = (28.0 * s).round() as i32;
            let r = Rect { x: lx, y: btn_y, w: bw, h: btn_h };
            if enabled && self.hovered.as_ref() == Some(&hit) {
                canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg);
            }
            text.draw_text(
                canvas,
                lbl,
                r.x,
                r.y,
                r.w,
                r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz,
                    bold: true,
                    color: if enabled { text_pri } else { text_mut },
                    align: TextAlign::Center,
                },
            );
            if enabled {
                self.hit_zones.push((r, hit));
            }
            lx += bw + btn_gap;
        }

        // Right-side toolbar actions: Terminal (F4), +Ordner, Hidden (.), Dual-Pane (F3)
        let mut rx = w - (8.0 * s).round() as i32;
        let right_btns: [(&str, UiHit, bool); 4] = [
            ("Split", UiHit::ToggleDualPane, dual_pane),
            (".Dot", UiHit::ToggleHidden, show_hidden),
            ("+Ordner", UiHit::NewFolder, false),
            (">_ Term", UiHit::OpenTerminal, false),
        ];
        for (lbl, hit, active) in right_btns {
            let tw = text.measure_width(
                lbl,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: active,
                    color: text_pri,
                    align: TextAlign::Center,
                },
            ).ceil() as i32;
            let bw = (tw + (16.0 * s).round() as i32).max((44.0 * s).round() as i32);
            rx -= bw;
            let r = Rect { x: rx, y: btn_y, w: bw, h: btn_h };
            let bg_c = if active {
                accent.with_alpha(48)
            } else if self.hovered.as_ref() == Some(&hit) {
                hover_bg
            } else {
                bg
            };
            canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, bg_c);
            canvas.stroke_rounded_rect(
                r.x as f32,
                r.y as f32,
                r.w as f32,
                r.h as f32,
                r_sm,
                line_t as f32,
                if active { accent } else { border },
            );
            text.draw_text(
                canvas,
                lbl,
                r.x,
                r.y,
                r.w,
                r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: active,
                    color: if active { accent } else { text_pri },
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((r, hit));
            rx -= btn_gap;
        }

        // Breadcrumb / Path Bar between nav & right action buttons
        let crumb_x = lx + (4.0 * s).round() as i32;
        let crumb_w = (rx - crumb_x - (4.0 * s).round() as i32).max(100);
        let crumb_r = Rect { x: crumb_x, y: btn_y, w: crumb_w, h: btn_h };
        canvas.fill_rounded_rect(crumb_r.x as f32, crumb_r.y as f32, crumb_r.w as f32, crumb_r.h as f32, r_sm, bg);
        canvas.stroke_rounded_rect(
            crumb_r.x as f32,
            crumb_r.y as f32,
            crumb_r.w as f32,
            crumb_r.h as f32,
            r_sm,
            line_t as f32,
            if input_mode == InputMode::PathEdit { accent } else { border },
        );

        if input_mode == InputMode::PathEdit {
            let txt = format!("{input_buf}▏");
            text.draw_text(
                canvas,
                &txt,
                crumb_r.x + (8.0 * s).round() as i32,
                crumb_r.y,
                crumb_r.w - (16.0 * s).round() as i32,
                crumb_r.h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: mono_sz,
                    bold: false,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
        } else if let Some(active_p) = panes.get(active_pane) {
            // Render clickable breadcrumb segments!
            let mut segs: Vec<(String, PathBuf)> = Vec::new();
            let mut accum = PathBuf::new();
            for comp in active_p.dir.components() {
                accum.push(comp.as_os_str());
                let lbl = match comp {
                    std::path::Component::RootDir => "/".to_string(),
                    _ => comp.as_os_str().to_string_lossy().into_owned(),
                };
                segs.push((lbl, accum.clone()));
            }
            // Show rightmost segments if path is deep
            let start_seg = segs.len().saturating_sub(6);
            let mut cx = crumb_r.x + (6.0 * s).round() as i32;
            let max_cx = crumb_r.x + crumb_r.w - (8.0 * s).round() as i32;
            for (i, (lbl, target_path)) in segs[start_seg..].iter().enumerate() {
                if i > 0 {
                    let sep_w = (12.0 * s).round() as i32;
                    if cx + sep_w >= max_cx {
                        break;
                    }
                    text.draw_text(
                        canvas,
                        "›",
                        cx,
                        crumb_r.y,
                        sep_w,
                        crumb_r.h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: small_sz,
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Center,
                        },
                    );
                    cx += sep_w;
                }
                let is_last = start_seg + i + 1 == segs.len();
                let seg_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: is_last,
                    color: if is_last { text_pri } else { text_sec },
                    align: TextAlign::Center,
                };
                let sw = (text.measure_width(lbl, seg_style).ceil() as i32 + (12.0 * s).round() as i32)
                    .min(max_cx - cx);
                if sw <= 12 {
                    break;
                }
                let sr = Rect {
                    x: cx,
                    y: crumb_r.y + (2.0 * s).round() as i32,
                    w: sw,
                    h: (crumb_r.h - (4.0 * s).round() as i32).max(14),
                };
                let hit = UiHit::Breadcrumb(target_path.clone());
                if self.hovered.as_ref() == Some(&hit) {
                    canvas.fill_rounded_rect(sr.x as f32, sr.y as f32, sr.w as f32, sr.h as f32, r_sm, hover_bg);
                }
                text.draw_text(canvas, lbl, sr.x, sr.y, sr.w, sr.h, seg_style);
                self.hit_zones.push((sr, hit));
                cx += sw;
            }
            self.hit_zones.push((crumb_r, UiHit::FocusPathEdit));
        }

        // =====================================================================
        // 3. OPTIONAL INLINE INPUT BAR (Filter / Rename / New Folder)
        // =====================================================================
        let mut body_y = tb_y + tb_h;
        if matches!(input_mode, InputMode::Filter | InputMode::NewFolder | InputMode::Rename) {
            let bar_h = (32.0 * s).round() as i32;
            canvas.fill_rect_fast(0, body_y, w, bar_h, bar_bg);
            canvas.fill_rect_fast(0, body_y + bar_h - line_t, w, line_t, accent);
            let prompt = match input_mode {
                InputMode::Filter => "Filter:",
                InputMode::NewFolder => "Neuer Ordner:",
                InputMode::Rename => "Umbenennen:",
                _ => "",
            };
            let pw = (112.0 * s).round() as i32;
            text.draw_text(
                canvas,
                prompt,
                (12.0 * s).round() as i32,
                body_y,
                pw,
                bar_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: accent,
                    align: TextAlign::Left,
                },
            );
            let val = format!("{input_buf}▏");
            text.draw_text(
                canvas,
                &val,
                (14.0 * s).round() as i32 + pw,
                body_y,
                w - pw - (170.0 * s).round() as i32,
                bar_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: mono_sz,
                    bold: false,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                "↵ OK   ESC Abbruch",
                w - (155.0 * s).round() as i32,
                body_y,
                (145.0 * s).round() as i32,
                bar_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_sz * 0.90).max(9.0),
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Right,
                },
            );
            body_y += bar_h;
        }

        // =====================================================================
        // 4. STATUS BAR (BOTTOM)
        // =====================================================================
        let status_h = (26.0 * s).round() as i32;
        let status_y = h - status_h;
        canvas.fill_rect_fast(0, status_y, w, status_h, bar_bg);
        canvas.fill_rect_fast(0, status_y, w, line_t, border);

        let left_status = if !status_msg.is_empty() {
            status_msg.to_string()
        } else if let Some(p) = panes.get(active_pane) {
            let dirs = p.entries.iter().filter(|e| e.is_dir).count();
            let files = p.entries.len().saturating_sub(dirs);
            let total_sz: u64 = p.entries.iter().map(|e| e.size).sum();
            let sel_info = p
                .entries
                .get(p.selected)
                .map(|e| {
                    if e.is_dir {
                        format!("  ·  [{}]", e.name)
                    } else {
                        format!("  ·  {} ({})", e.name, format_size(e.size))
                    }
                })
                .unwrap_or_default();
            format!("{dirs} Ordner, {files} Dateien ({}){sel_info}", format_size(total_sz))
        } else {
            String::new()
        };

        let right_status = match clipboard_desc {
            Some(cb) => format!("{cb}  ·  Frei: {free_space_str}"),
            None => format!("F3 Split  ·  F4 Term  ·  Ctrl+F Filter  ·  Frei: {free_space_str}"),
        };
        let rs_w = (w as f32 * 0.44).round() as i32;
        text.draw_text(
            canvas,
            &left_status,
            (10.0 * s).round() as i32,
            status_y,
            (w - rs_w - (24.0 * s).round() as i32).max(120),
            status_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (small_sz * 0.92).max(9.5),
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            &right_status,
            w - rs_w - (10.0 * s).round() as i32,
            status_y,
            rs_w,
            status_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (small_sz * 0.88).max(9.0),
                bold: false,
                color: text_mut,
                align: TextAlign::Right,
            },
        );

        // =====================================================================
        // 5. MAIN BODY: LEFT SIDEBAR + 1 OR 2 FILE PANES
        // =====================================================================
        let body_h = (status_y - body_y).max(60);
        let sidebar_w = if w >= (680.0 * s) as i32 {
            (178.0 * s).round() as i32
        } else {
            0
        };

        if sidebar_w > 0 {
            canvas.fill_rect_fast(0, body_y, sidebar_w, body_h, bar_bg);
            canvas.fill_rect_fast(sidebar_w - line_t, body_y, line_t, body_h, border);

            let mut sy = body_y + (10.0 * s).round() as i32;
            text.draw_text(
                canvas,
                "ORTE & LAUFWERKE",
                (12.0 * s).round() as i32,
                sy,
                sidebar_w - (20.0 * s).round() as i32,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: (small_sz * 0.84).max(9.0),
                    bold: true,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            sy += (24.0 * s).round() as i32;

            let active_dir = panes.get(active_pane).map(|p| p.dir);
            let item_h = (30.0 * s).round() as i32;
            let badge_s = (20.0 * s).round() as i32;

            for place in places {
                if sy + item_h > status_y - 4 {
                    break;
                }
                let r = Rect {
                    x: (6.0 * s).round() as i32,
                    y: sy,
                    w: sidebar_w - (12.0 * s).round() as i32,
                    h: item_h,
                };
                let is_cur = active_dir == Some(&place.path);
                let hit = UiHit::Sidebar(place.path.clone());
                if is_cur {
                    canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, sel_bg);
                } else if self.hovered.as_ref() == Some(&hit) {
                    canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg);
                }

                let bx = r.x + (7.0 * s).round() as i32;
                let by = r.y + (r.h - badge_s) / 2;
                canvas.fill_rounded_rect(
                    bx as f32,
                    by as f32,
                    badge_s as f32,
                    badge_s as f32,
                    (3.0 * s).clamp(2.0, 6.0),
                    if is_cur { accent } else { surface },
                );
                text.draw_text(
                    canvas,
                    &place.badge,
                    bx,
                    by,
                    badge_s,
                    badge_s,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_sz * 0.78).max(8.5),
                        bold: true,
                        color: if is_cur { accent_txt } else { accent },
                        align: TextAlign::Center,
                    },
                );
                text.draw_text(
                    canvas,
                    &place.label,
                    bx + badge_s + (8.0 * s).round() as i32,
                    r.y,
                    r.w - badge_s - (22.0 * s).round() as i32,
                    r.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: is_cur,
                        color: if is_cur { text_pri } else { text_sec },
                        align: TextAlign::Left,
                    },
                );
                self.hit_zones.push((r, hit));
                sy += item_h + (2.0 * s).round() as i32;
            }
        }

        // File Panes (1 in single mode, 2 side-by-side in Dual-Pane mode!)
        let panes_x = sidebar_w;
        let panes_total_w = (w - panes_x).max(160);
        let pane_count = if dual_pane { panes.len().min(2) } else { 1 };
        let pane_w = panes_total_w / pane_count as i32;

        let hdr_h = (26.0 * s).round() as i32;
        let row_h = (28.0 * s).round() as i32;
        self.visible_rows_per_pane = ((body_h - hdr_h) / row_h.max(1)).max(1) as usize;

        for (p_idx, pane) in panes.iter().take(pane_count).enumerate() {
            let px = panes_x + (p_idx as i32) * pane_w;
            let pw = if p_idx + 1 == pane_count {
                panes_total_w - (p_idx as i32) * pane_w
            } else {
                pane_w
            };
            let pane_rect = Rect {
                x: px,
                y: body_y,
                w: pw,
                h: body_h,
            };
            self.pane_rects[p_idx] = Some(pane_rect);
            let is_active_pane = p_idx == active_pane;

            if p_idx > 0 {
                canvas.fill_rect_fast(px, body_y, line_t, body_h, border);
            }

            // Column Header Row
            canvas.fill_rect_fast(px, body_y, pw, hdr_h, surface);
            canvas.fill_rect_fast(
                px,
                body_y + hdr_h - line_t,
                pw,
                line_t,
                if dual_pane && is_active_pane { accent } else { border },
            );

            let mod_w = if pw >= (520.0 * s) as i32 { (132.0 * s).round() as i32 } else { 0 };
            let kind_w = if pw >= (400.0 * s) as i32 { (76.0 * s).round() as i32 } else { 0 };
            let size_w = (84.0 * s).round() as i32;
            let sb_w = (10.0 * s).round() as i32;
            let name_w = (pw - size_w - kind_w - mod_w - sb_w - (12.0 * s).round() as i32).max(90);

            let arrow = if pane.sort_asc { " ▲" } else { " ▼" };
            let cols: [(SortColumn, &str, i32, i32, TextAlign); 4] = [
                (SortColumn::Name, "Name", px + (10.0 * s).round() as i32, name_w, TextAlign::Left),
                (SortColumn::Size, "Größe", px + (10.0 * s).round() as i32 + name_w, size_w, TextAlign::Right),
                (SortColumn::Kind, "Typ", px + (10.0 * s).round() as i32 + name_w + size_w, kind_w, TextAlign::Center),
                (SortColumn::Modified, "Geändert", px + (10.0 * s).round() as i32 + name_w + size_w + kind_w, mod_w, TextAlign::Right),
            ];

            for (col_id, label, cx, cw, align) in cols {
                if cw <= 0 {
                    continue;
                }
                let r = Rect { x: cx, y: body_y, w: cw, h: hdr_h };
                let hit = UiHit::SortBy(p_idx, col_id);
                if self.hovered.as_ref() == Some(&hit) {
                    canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, hover_bg);
                }
                let txt = if pane.sort_col == col_id {
                    format!("{label}{arrow}")
                } else {
                    label.to_string()
                };
                text.draw_text(
                    canvas,
                    &txt,
                    r.x + (4.0 * s).round() as i32,
                    r.y,
                    (r.w - (8.0 * s).round() as i32).max(12),
                    r.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 0.92).max(9.5),
                        bold: pane.sort_col == col_id,
                        color: if pane.sort_col == col_id { accent } else { text_sec },
                        align,
                    },
                );
                self.hit_zones.push((r, hit));
            }

            // Rows
            let list_y = body_y + hdr_h;
            let list_h = (body_h - hdr_h).max(20);

            if let Some(err) = pane.error {
                text.draw_text(
                    canvas,
                    err,
                    px + (16.0 * s).round() as i32,
                    list_y + (20.0 * s).round() as i32,
                    pw - (32.0 * s).round() as i32,
                    (32.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: ui_sz,
                        bold: false,
                        color: err_col,
                        align: TextAlign::Center,
                    },
                );
            } else if pane.entries.is_empty() {
                let empty_lbl = if !pane.filter.is_empty() {
                    "Keine Treffer für diesen Filter"
                } else {
                    "Ordner ist leer"
                };
                text.draw_text(
                    canvas,
                    empty_lbl,
                    px + (16.0 * s).round() as i32,
                    list_y + (24.0 * s).round() as i32,
                    pw - (32.0 * s).round() as i32,
                    (32.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: ui_sz,
                        bold: false,
                        color: text_mut,
                        align: TextAlign::Center,
                    },
                );
            } else {
                let badge_w = (32.0 * s).round() as i32;
                let badge_h = (18.0 * s).round() as i32;

                for vis_i in 0..self.visible_rows_per_pane {
                    let e_idx = pane.scroll + vis_i;
                    let Some(entry) = pane.entries.get(e_idx) else {
                        break;
                    };
                    let ry = list_y + (vis_i as i32) * row_h;
                    if ry + row_h > status_y {
                        break;
                    }
                    let row_r = Rect {
                        x: px + (4.0 * s).round() as i32,
                        y: ry,
                        w: pw - sb_w - (6.0 * s).round() as i32,
                        h: row_h,
                    };
                    let hit = UiHit::PaneRow(p_idx, e_idx);
                    let is_sel = e_idx == pane.selected;
                    let is_hov = self.hovered.as_ref() == Some(&hit);

                    if is_sel {
                        canvas.fill_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            if is_active_pane { sel_bg } else { hover_bg },
                        );
                    } else if is_hov {
                        canvas.fill_rounded_rect(
                            row_r.x as f32,
                            row_r.y as f32 + 1.0,
                            row_r.w as f32,
                            row_r.h as f32 - 2.0,
                            r_sm,
                            hover_bg,
                        );
                    } else if vis_i % 2 == 1 {
                        canvas.fill_rect_fast(row_r.x, row_r.y, row_r.w, row_r.h, row_alt);
                    }

                    // Color-coded type badge
                    let badge_col = match entry.kind {
                        EntryKind::Dir => warn_col,
                        EntryKind::Code => accent,
                        EntryKind::Config => info_col,
                        EntryKind::Image => ok_col,
                        EntryKind::Archive => Color::rgba(196, 132, 252, 255),
                        EntryKind::Binary => err_col,
                        EntryKind::AudioVideo => Color::rgba(76, 209, 224, 255),
                        _ => text_sec,
                    };
                    let bx = px + (10.0 * s).round() as i32;
                    let by = ry + (row_h - badge_h) / 2;
                    canvas.fill_rounded_rect(
                        bx as f32,
                        by as f32,
                        badge_w as f32,
                        badge_h as f32,
                        (3.0 * s).clamp(2.0, 5.0),
                        badge_col.with_alpha(if is_light { 36 } else { 42 }),
                    );
                    text.draw_text(
                        canvas,
                        &entry.ext_badge,
                        bx,
                        by,
                        badge_w,
                        badge_h,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_sz * 0.76).max(8.5),
                            bold: true,
                            color: badge_col,
                            align: TextAlign::Center,
                        },
                    );

                    // Name
                    let nx = bx + badge_w + (8.0 * s).round() as i32;
                    let nw = (px + (10.0 * s).round() as i32 + name_w - nx).max(40);
                    let display_name = if entry.is_symlink {
                        format!("{} ↗", entry.name)
                    } else {
                        entry.name.clone()
                    };
                    let name_col = if entry.is_hidden {
                        text_sec
                    } else if entry.is_dir {
                        text_pri
                    } else {
                        text_pri
                    };
                    text.draw_text(
                        canvas,
                        &display_name,
                        nx,
                        ry,
                        nw,
                        row_h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: ui_sz * 0.94,
                            bold: entry.is_dir || is_sel,
                            color: name_col,
                            align: TextAlign::Left,
                        },
                    );

                    // Size
                    let sz_txt = if entry.is_dir {
                        "—".to_string()
                    } else {
                        format_size(entry.size)
                    };
                    text.draw_text(
                        canvas,
                        &sz_txt,
                        px + (10.0 * s).round() as i32 + name_w,
                        ry,
                        size_w - (6.0 * s).round() as i32,
                        row_h,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (mono_sz * 0.92).max(9.5),
                            bold: false,
                            color: text_sec,
                            align: TextAlign::Right,
                        },
                    );

                    // Kind
                    if kind_w > 0 {
                        text.draw_text(
                            canvas,
                            entry.kind.label(),
                            px + (10.0 * s).round() as i32 + name_w + size_w,
                            ry,
                            kind_w,
                            row_h,
                            TextStyle {
                                font_family: Some(&ui_font),
                                monospace: false,
                                size: (small_sz * 0.90).max(9.0),
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Center,
                            },
                        );
                    }

                    // Modified timestamp
                    if mod_w > 0 {
                        text.draw_text(
                            canvas,
                            &entry.modified_str,
                            px + (10.0 * s).round() as i32 + name_w + size_w + kind_w,
                            ry,
                            mod_w - (6.0 * s).round() as i32,
                            row_h,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: (mono_sz * 0.88).max(9.0),
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Right,
                            },
                        );
                    }

                    self.hit_zones.push((row_r, hit));
                }

                // Scrollbar thumb when entries exceed visible rows
                if pane.entries.len() > self.visible_rows_per_pane {
                    let max_scroll = pane.entries.len() - self.visible_rows_per_pane;
                    let thumb_h = ((self.visible_rows_per_pane as f32 / pane.entries.len() as f32)
                        * list_h as f32)
                        .clamp(24.0 * s, list_h as f32);
                    let frac = (pane.scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
                    let thumb_y = list_y as f32 + frac * (list_h as f32 - thumb_h);
                    let sw = (4.0 * s).round().max(3.0);
                    canvas.fill_rounded_rect(
                        (px + pw) as f32 - sw - (3.0 * s),
                        thumb_y,
                        sw,
                        thumb_h,
                        sw * 0.5,
                        text_sec.with_alpha(120),
                    );
                }
            }

            self.hit_zones.push((pane_rect, UiHit::PaneArea(p_idx)));
        }
    }
}
