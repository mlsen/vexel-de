use std::path::PathBuf;

use vexel_i18n::{format_bytes, format_decimal};
use vexel_protocol::{Appearance, Theme};
use vexel_ui::{
    draw_confirm_modal, draw_focus_ring, draw_spinner, Canvas, Color, ModalFocus, ScrollbarMetrics,
    TextAlign, TextEngine, TextStyle, UiRect,
};

use crate::scanner::{CleanupEntry, CleanupKind, DiskTree, HomeSnapshot, VolumeInfo};
use crate::viz::{
    compute_squarified_treemap, compute_sunburst_arcs, hit_test_sunburst, SunburstArc, SunburstHit,
    SunburstLayout, TreemapCell, VizMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskTab {
    Analyze,
    Cleanup,
    Snapshots,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskHit {
    SelectTab(DiskTab),
    ScanPath(PathBuf),
    GoUp,
    Rescan,
    Breadcrumb(usize),
    SetVizMode(VizMode),
    VizNode(usize),
    VizHub,
    TableRow(usize), // node_id
    OpenFiles,
    OpenTerm,
    MoveToTrash,
    DeletePerm,
    RefreshCleanup,
    RunCleanup(CleanupKind),
    RefreshSnapshots,
    CreateSnapshot,
    OpenSnapshot(PathBuf),
    DeleteSnapshot(u64),
    DismissStatus,
    ModalConfirm,
    ModalCancel,
}

pub struct ModalInfo<'a> {
    pub title: &'a str,
    pub message: &'a str,
    pub confirm_label: &'a str,
    pub cancel_label: &'a str,
    pub destructive: bool,
    /// The button that Enter presses.
    pub focus: ModalFocus,
}

pub struct ScanProgressView {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub elapsed_secs: f32,
}

pub struct RenderView<'a> {
    pub theme: &'a Theme,
    pub tab: DiskTab,
    pub viz_mode: VizMode,
    pub volumes: &'a [VolumeInfo],
    pub home_path: Option<&'a PathBuf>,
    pub active_scan_root: &'a PathBuf,
    pub tree: Option<&'a DiskTree>,
    pub current_node: usize,
    pub selected_node: Option<usize>,
    pub hovered_node: Option<usize>,
    pub scroll_row: usize,
    /// First card shown in the Cleanup or Snapshots tab.
    pub card_scroll: usize,
    pub hovered: Option<&'a DiskHit>,
    /// The button of the Cleanup tab with the keyboard.
    pub focused: Option<&'a DiskHit>,
    pub scanning: Option<ScanProgressView>,
    pub cleanup_entries: &'a [CleanupEntry],
    pub cleanup_busy: Option<&'a str>,
    pub cleanup_elapsed_secs: f32,
    /// Entries that are being deleted or moved to the trash.
    pub removing: &'a [usize],
    pub removing_label: Option<&'a str>,
    pub removing_elapsed_secs: f32,
    pub snapshots: &'a [HomeSnapshot],
    pub snapshots_loaded: bool,
    pub status_msg: &'a str,
    pub status_is_err: bool,
    pub list_sb_hovered: bool,
    pub list_sb_dragging: bool,
    pub modal: Option<ModalInfo<'a>>,
}

impl RenderView<'_> {
    /// Whether the entry, or a folder above it, is being removed.
    fn is_removing(&self, node_id: usize) -> bool {
        self.tree.is_some_and(|tree| {
            self.removing
                .iter()
                .any(|&removed| tree.is_within(node_id, removed))
        })
    }
}

pub struct DiskRenderer {
    pub hit_zones: Vec<(HitRect, DiskHit)>,
    pub treemap_cells: Vec<TreemapCell>,
    pub sunburst_arcs: Vec<SunburstArc>,
    pub sunburst_layout: Option<SunburstLayout>,
    pub table_rect: Option<HitRect>,
    pub list_scrollbar: Option<ScrollbarMetrics>,
    /// Rows of the file list that fit.
    pub visible_rows: usize,
    /// Rows or cards of the current tab that fit, and how far apart they are in pixels.
    pub page_rows: usize,
    pub row_step: f32,
    pub render_scale: f32,
    /// Physical `(x, y, w, h)` of the footer status bar (spinner + scan progress), so busy
    /// ticks can damage just that strip.
    pub footer_rect: Option<(i32, i32, i32, i32)>,
}

impl DiskRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            treemap_cells: Vec::new(),
            sunburst_arcs: Vec::new(),
            sunburst_layout: None,
            table_rect: None,
            list_scrollbar: None,
            visible_rows: 8,
            page_rows: 8,
            row_step: 28.0,
            render_scale: 1.0,
            footer_rect: None,
        }
    }

    pub fn hit_test(&self, logical_x: f64, logical_y: f64) -> Option<DiskHit> {
        let s = self.render_scale as f64;
        let px = logical_x * s;
        let py = logical_y * s;

        // Modals & explicit buttons take priority over visualization geometry
        for (rect, hit) in self.hit_zones.iter().rev() {
            if rect.contains(px, py) {
                return Some(hit.clone());
            }
        }

        // Treemap cell hit-test
        for cell in &self.treemap_cells {
            if cell.contains(px as f32, py as f32) {
                return Some(DiskHit::VizNode(cell.node_id));
            }
        }

        // Sunburst polar hit-test
        if let Some(layout) = self.sunburst_layout {
            if let Some(hit) = hit_test_sunburst(layout, &self.sunburst_arcs, px as f32, py as f32)
            {
                return Some(match hit {
                    SunburstHit::Hub => DiskHit::VizHub,
                    SunburstHit::Arc(id) => DiskHit::VizNode(id),
                });
            }
        }

        None
    }

    pub fn is_over_table(&self, logical_x: f64, logical_y: f64) -> bool {
        let s = self.render_scale as f64;
        self.table_rect
            .map(|r| r.contains(logical_x * s, logical_y * s))
            .unwrap_or(false)
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        view: &RenderView<'_>,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.treemap_cells.clear();
        self.sunburst_arcs.clear();
        self.sunburst_layout = None;
        self.table_rect = None;
        self.list_scrollbar = None;
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let is_light = view.theme.meta.appearance == Appearance::Light;

        let bg = Color::from_hex_or(&view.theme.colors.bg, Color::rgba(22, 24, 34, 255));
        let surface = Color::from_hex_or(&view.theme.colors.surface, Color::rgba(32, 36, 48, 255));
        let sidebar_bg =
            Color::from_hex_or(&view.theme.colors.taskbar, Color::rgba(17, 19, 27, 255));
        let border = Color::from_hex_or(&view.theme.colors.border, Color::rgba(52, 58, 76, 255));
        let accent = Color::from_hex_or(&view.theme.colors.accent, Color::rgba(116, 168, 252, 255));
        let ok_col = Color::from_hex_or(&view.theme.colors.ok, Color::rgba(122, 210, 146, 255));
        let warn_col = Color::from_hex_or(&view.theme.colors.warn, Color::rgba(235, 192, 108, 255));
        let err_col = Color::from_hex_or(&view.theme.colors.err, Color::rgba(229, 91, 105, 255));
        let text_pri = Color::from_hex_or(&view.theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &view.theme.colors.text_secondary,
            Color::rgba(168, 178, 198, 255),
        );
        let text_mut = Color::from_hex_or(
            &view.theme.colors.text_muted,
            Color::rgba(112, 122, 142, 255),
        );
        let accent_txt = if is_light {
            Color::WHITE
        } else {
            Color::rgba(18, 20, 28, 255)
        };
        let hover_bg = if is_light {
            Color::rgba(15, 23, 42, 16)
        } else {
            Color::rgba(255, 255, 255, 18)
        };

        let ui_font = view.theme.typography.ui_font.clone();
        let mono_font = view.theme.typography.mono_font.clone();
        let base_sz = (view.theme.typography.base_size * s).clamp(11.0, 36.0);
        let title_sz = (base_sz * 1.18).clamp(13.0, 42.0);
        let sub_sz = (base_sz * 0.92).clamp(10.0, 32.0);
        let tiny_sz = (base_sz * 0.80).clamp(9.0, 28.0);
        let rad = (6.0 * s).clamp(3.0, 10.0);
        let pad = (12.0 * s).round() as i32;

        canvas.clear(bg);

        // -----------------------------------------------------------------
        // 1. Left Sidebar (Navigation + Quick Targets + Mounted Volumes)
        // -----------------------------------------------------------------
        let side_w = ((232.0 * s).round() as i32).min(w / 3);
        canvas.fill_rect(0.0, 0.0, side_w as f32, h as f32, sidebar_bg);
        canvas.fill_rect((side_w - 1) as f32, 0.0, 1.0, h as f32, border);

        let mut sy = pad;
        let app_title = vexel_i18n::t("disk.title");
        text.draw_text(
            canvas,
            &app_title,
            pad,
            sy,
            side_w - pad * 2,
            (24.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        sy += (24.0 * s).round() as i32;
        let app_sub = vexel_i18n::t("disk.subtitle");
        text.draw_text_ellipsized(
            canvas,
            &app_sub,
            pad,
            sy,
            side_w - pad * 2,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: tiny_sz,
                bold: false,
                color: text_mut,
                align: TextAlign::Left,
            },
        );
        sy += (26.0 * s).round() as i32;

        // Main View Tabs
        let tab_h = (32.0 * s).round() as i32;
        let tab_gap = (4.0 * s).round() as i32;
        let reclaimable_total: u64 = view
            .cleanup_entries
            .iter()
            .filter(|e| e.kind != CleanupKind::NixStore)
            .map(|e| e.size_bytes)
            .sum();

        for (tab, key) in [
            (DiskTab::Analyze, "disk.tab.analyze"),
            (DiskTab::Cleanup, "disk.tab.cleanup"),
            (DiskTab::Snapshots, "disk.tab.snapshots"),
        ] {
            let rect = HitRect {
                x: (10.0 * s).round() as i32,
                y: sy,
                w: side_w - (20.0 * s).round() as i32,
                h: tab_h,
            };
            let hit = DiskHit::SelectTab(tab);
            let active = view.tab == tab;
            let hovered = view.hovered == Some(&hit);
            if active {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    rad,
                    accent.with_alpha(46),
                );
                canvas.fill_rect(
                    rect.x as f32,
                    (rect.y + (6.0 * s) as i32) as f32,
                    (3.0 * s).max(2.0),
                    (rect.h - (12.0 * s) as i32) as f32,
                    accent,
                );
            } else if hovered {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    rad,
                    hover_bg,
                );
            }
            let lbl = vexel_i18n::t(key);
            let badge_txt = if tab == DiskTab::Cleanup && reclaimable_total >= 1024 * 1024 {
                Some(format_bytes(reclaimable_total))
            } else {
                None
            };
            let badge_w = if badge_txt.is_some() {
                (62.0 * s).round() as i32
            } else {
                0
            };
            text.draw_text_ellipsized(
                canvas,
                &lbl,
                rect.x + (12.0 * s).round() as i32,
                rect.y,
                (rect.w - (18.0 * s).round() as i32 - badge_w).max(40),
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: base_sz * 0.94,
                    bold: active,
                    color: if active { accent } else { text_pri },
                    align: TextAlign::Left,
                },
            );
            if let Some(bt) = badge_txt {
                text.draw_text(
                    canvas,
                    &bt,
                    rect.x + rect.w - badge_w - (6.0 * s).round() as i32,
                    rect.y,
                    badge_w,
                    rect.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: tiny_sz * 0.92,
                        bold: true,
                        color: warn_col,
                        align: TextAlign::Right,
                    },
                );
            }
            self.hit_zones.push((rect, hit));
            sy += tab_h + tab_gap;
        }

        // Quick Locations
        sy += (10.0 * s).round() as i32;
        canvas.fill_rect(
            pad as f32,
            sy as f32,
            (side_w - pad * 2) as f32,
            1.0,
            border,
        );
        sy += (10.0 * s).round() as i32;
        let loc_hdr = vexel_i18n::t("disk.sidebar.locations");
        text.draw_text(
            canvas,
            &loc_hdr,
            pad,
            sy,
            side_w - pad * 2,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: tiny_sz,
                bold: true,
                color: text_mut,
                align: TextAlign::Left,
            },
        );
        sy += (22.0 * s).round() as i32;

        let mut quick_targets: Vec<(String, PathBuf)> = Vec::new();
        if let Some(home) = view.home_path {
            quick_targets.push((vexel_i18n::t("disk.vol_home"), home.clone()));
        }
        quick_targets.push((vexel_i18n::t("disk.vol_root"), PathBuf::from("/")));

        let q_h = (28.0 * s).round() as i32;
        for (lbl, path) in quick_targets {
            let rect = HitRect {
                x: (10.0 * s).round() as i32,
                y: sy,
                w: side_w - (20.0 * s).round() as i32,
                h: q_h,
            };
            let hit = DiskHit::ScanPath(path.clone());
            let active = view.tab == DiskTab::Analyze && view.active_scan_root == &path;
            let hovered = view.hovered == Some(&hit);
            if active {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    rad,
                    surface,
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    rad,
                    1.0,
                    accent.with_alpha(130),
                );
            } else if hovered {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    rad,
                    hover_bg,
                );
            }
            text.draw_text_ellipsized(
                canvas,
                &lbl,
                rect.x + (10.0 * s).round() as i32,
                rect.y,
                rect.w - (20.0 * s).round() as i32,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: active,
                    color: if active { text_pri } else { text_sec },
                    align: TextAlign::Left,
                },
            );
            self.hit_zones.push((rect, hit));
            sy += q_h + (4.0 * s).round() as i32;
        }

        // Mounted Volumes with Capacity Bars
        sy += (10.0 * s).round() as i32;
        let vol_hdr = vexel_i18n::t("disk.sidebar.volumes");
        text.draw_text(
            canvas,
            &vol_hdr,
            pad,
            sy,
            side_w - pad * 2,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: tiny_sz,
                bold: true,
                color: text_mut,
                align: TextAlign::Left,
            },
        );
        sy += (22.0 * s).round() as i32;

        let vol_h = (52.0 * s).round() as i32;
        for vol in view.volumes {
            if sy + vol_h > h - pad {
                break;
            }
            let rect = HitRect {
                x: (10.0 * s).round() as i32,
                y: sy,
                w: side_w - (20.0 * s).round() as i32,
                h: vol_h,
            };
            let hit = DiskHit::ScanPath(vol.mount_point.clone());
            let active = view.tab == DiskTab::Analyze && view.active_scan_root == &vol.mount_point;
            let hovered = view.hovered == Some(&hit);
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                rad,
                if active {
                    surface
                } else if hovered {
                    hover_bg
                } else {
                    bg.with_alpha(120)
                },
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                rad,
                1.0,
                if active { accent } else { border },
            );

            let vx = rect.x + (8.0 * s).round() as i32;
            let vw = rect.w - (16.0 * s).round() as i32;
            let pct = (vol.used_ratio() * 100.0).round() as u32;
            text.draw_text_ellipsized(
                canvas,
                &vol.label,
                vx,
                rect.y + (5.0 * s).round() as i32,
                vw - (36.0 * s).round() as i32,
                (16.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: sub_sz * 0.94,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let pct_txt = format!("{pct}%");
            let bar_col = if pct >= 90 {
                err_col
            } else if pct >= 75 {
                warn_col
            } else {
                accent
            };
            text.draw_text(
                canvas,
                &pct_txt,
                vx + vw - (34.0 * s).round() as i32,
                rect.y + (5.0 * s).round() as i32,
                (34.0 * s).round() as i32,
                (16.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz * 0.92,
                    bold: true,
                    color: bar_col,
                    align: TextAlign::Right,
                },
            );

            let cap_txt = format!(
                "{} / {}",
                format_bytes(vol.used_bytes),
                format_bytes(vol.total_bytes)
            );
            text.draw_text_ellipsized(
                canvas,
                &cap_txt,
                vx,
                rect.y + (21.0 * s).round() as i32,
                vw,
                (14.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz * 0.88,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );

            let bar_y = (rect.y + rect.h - (10.0 * s).round() as i32) as f32;
            let bar_h = (4.0 * s).max(3.0);
            canvas.fill_rounded_rect(vx as f32, bar_y, vw as f32, bar_h, bar_h * 0.5, border);
            let fill_w =
                (vw as f32 * vol.used_ratio()).max(if vol.used_bytes > 0 { 3.0 } else { 0.0 });
            canvas.fill_rounded_rect(vx as f32, bar_y, fill_w, bar_h, bar_h * 0.5, bar_col);

            self.hit_zones.push((rect, hit));
            sy += vol_h + (6.0 * s).round() as i32;
        }

        // -----------------------------------------------------------------
        // 2. Main Content Area (Analyze OR Cleanup)
        // -----------------------------------------------------------------
        let main_x = side_w;
        let main_w = (w - side_w).max(200);
        let footer_h = (36.0 * s).round() as i32;
        let body_h = (h - footer_h).max(120);

        match view.tab {
            DiskTab::Analyze => self.render_analyze_view(
                canvas, text, view, main_x, 0, main_w, body_h, s, rad, pad, bg, surface, border,
                accent, accent_txt, ok_col, warn_col, err_col, hover_bg, text_pri, text_sec,
                text_mut, &ui_font, &mono_font, base_sz, sub_sz, tiny_sz, is_light,
            ),
            DiskTab::Cleanup => self.render_cleanup_view(
                canvas, text, view, main_x, 0, main_w, body_h, s, rad, pad, bg, surface, border,
                accent, accent_txt, ok_col, warn_col, err_col, hover_bg, text_pri, text_sec,
                text_mut, &ui_font, &mono_font, title_sz, sub_sz, tiny_sz,
            ),
            DiskTab::Snapshots => self.render_snapshots_view(
                canvas, text, view, main_x, 0, main_w, body_h, s, rad, pad, surface, border,
                accent, accent_txt, err_col, hover_bg, text_pri, text_sec, text_mut, &ui_font,
                &mono_font, title_sz, sub_sz, tiny_sz,
            ),
        }

        // -----------------------------------------------------------------
        // 3. Bottom Footer Bar (Status / Scan Progress + Action Buttons)
        // -----------------------------------------------------------------
        let foot_y = h - footer_h;
        self.footer_rect = Some((main_x, foot_y, main_w, footer_h));
        canvas.fill_rect(
            main_x as f32,
            foot_y as f32,
            main_w as f32,
            footer_h as f32,
            sidebar_bg,
        );
        canvas.fill_rect(main_x as f32, foot_y as f32, main_w as f32, 1.0, border);

        let mut right_x = main_x + main_w - pad;
        if view.tab == DiskTab::Analyze {
            let can_act = view.scanning.is_none()
                && view.tree.is_some()
                && view.selected_node.is_some_and(|id| !view.is_removing(id));
            let btns: [(DiskHit, &str, bool); 4] = [
                (DiskHit::DeletePerm, "disk.action.delete", true),
                (DiskHit::MoveToTrash, "disk.action.trash", false),
                (DiskHit::OpenTerm, "disk.action.terminal", false),
                (DiskHit::OpenFiles, "disk.action.files", false),
            ];
            let btn_h = (24.0 * s).round() as i32;
            let btn_y = foot_y + (footer_h - btn_h) / 2;
            let btn_gap = (6.0 * s).round() as i32;
            for (hit, key, danger) in btns {
                let lbl = vexel_i18n::t(key);
                let style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: true,
                    color: if !can_act {
                        text_mut
                    } else if danger {
                        err_col
                    } else {
                        text_pri
                    },
                    align: TextAlign::Center,
                };
                let tw = text.measure_width(&lbl, style).ceil() as i32;
                let bw = (tw + (18.0 * s).round() as i32).max((58.0 * s).round() as i32);
                let bx = right_x - bw;
                let rect = HitRect {
                    x: bx,
                    y: btn_y,
                    w: bw,
                    h: btn_h,
                };
                let hov = can_act && view.hovered == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    (4.0 * s).clamp(3.0, 6.0),
                    if hov {
                        if danger {
                            err_col.with_alpha(44)
                        } else {
                            hover_bg
                        }
                    } else {
                        surface
                    },
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    (4.0 * s).clamp(3.0, 6.0),
                    1.0,
                    if hov {
                        if danger {
                            err_col
                        } else {
                            accent
                        }
                    } else {
                        border
                    },
                );
                text.draw_text(canvas, &lbl, rect.x, rect.y, rect.w, rect.h, style);
                if can_act {
                    self.hit_zones.push((rect, hit));
                }
                right_x = bx - btn_gap;
            }
        }

        // Left side of footer: spinner/progress OR status message OR scan stats
        let mut status_x = main_x + pad;
        let has_error = view.status_is_err && !view.status_msg.is_empty();
        let busy = match (view.cleanup_busy, view.removing_label) {
            (Some(label), _) => Some((label, view.cleanup_elapsed_secs)),
            // An error (say of the entry before) is not hidden while the next one goes.
            (None, Some(label)) if !has_error => Some((label, view.removing_elapsed_secs)),
            _ => None,
        };
        if let Some(ref prog) = view.scanning {
            let sp_r = (6.5 * s).clamp(5.0, 10.0);
            draw_spinner(
                canvas,
                status_x as f32 + sp_r,
                foot_y as f32 + footer_h as f32 * 0.5,
                sp_r,
                (1.8 * s).max(1.5),
                prog.elapsed_secs,
                accent,
            );
            status_x += (sp_r * 2.0 + 8.0 * s).round() as i32;
            let msg = vexel_i18n::tf(
                "disk.status.scanning",
                &[
                    ("bytes", &format_bytes(prog.bytes)),
                    ("files", &prog.files.to_string()),
                    ("dirs", &prog.dirs.to_string()),
                ],
            );
            text.draw_text_ellipsized(
                canvas,
                &msg,
                status_x,
                foot_y,
                (right_x - status_x - pad).max(40),
                footer_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: true,
                    color: accent,
                    align: TextAlign::Left,
                },
            );
        } else if let Some((busy_lbl, elapsed_secs)) = busy {
            let sp_r = (6.5 * s).clamp(5.0, 10.0);
            draw_spinner(
                canvas,
                status_x as f32 + sp_r,
                foot_y as f32 + footer_h as f32 * 0.5,
                sp_r,
                (1.8 * s).max(1.5),
                elapsed_secs,
                accent,
            );
            status_x += (sp_r * 2.0 + 8.0 * s).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                busy_lbl,
                status_x,
                foot_y,
                (right_x - status_x - pad).max(40),
                footer_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: true,
                    color: accent,
                    align: TextAlign::Left,
                },
            );
        } else if !view.status_msg.is_empty() {
            let st_rect = HitRect {
                x: status_x,
                y: foot_y,
                w: (right_x - status_x - pad).max(40),
                h: footer_h,
            };
            text.draw_text_ellipsized(
                canvas,
                view.status_msg,
                st_rect.x,
                st_rect.y,
                st_rect.w,
                st_rect.h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: view.status_is_err,
                    color: if view.status_is_err { err_col } else { ok_col },
                    align: TextAlign::Left,
                },
            );
            self.hit_zones.push((st_rect, DiskHit::DismissStatus));
        } else if let Some(tree) = view.tree {
            let cur = tree.node(view.current_node);
            let summary = if let Some(n) = cur {
                vexel_i18n::tf(
                    "disk.status.ready",
                    &[
                        ("size", &format_bytes(n.size_bytes)),
                        ("items", &n.item_count.to_string()),
                        ("ms", &tree.scan_duration_ms.to_string()),
                    ],
                )
            } else {
                String::new()
            };
            text.draw_text_ellipsized(
                canvas,
                &summary,
                status_x,
                foot_y,
                (right_x - status_x - pad).max(40),
                footer_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
        }

        if view.tab == DiskTab::Cleanup {
            let mut zones = self.hit_zones.iter();
            if let Some((r, _)) = zones.find(|(_, hit)| view.focused == Some(hit)) {
                let rect = UiRect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
                draw_focus_ring(canvas, rect, s, view.theme);
            }
        }

        // -----------------------------------------------------------------
        // 4. Confirmation Modal Overlay (if open)
        // -----------------------------------------------------------------
        if let Some(modal) = &view.modal {
            self.hit_zones.clear();
            self.treemap_cells.clear();
            self.sunburst_arcs.clear();
            self.sunburst_layout = None;
            self.list_scrollbar = None;
            let (confirm_r, cancel_r) = draw_confirm_modal(
                canvas,
                text,
                w as f32,
                h as f32,
                s,
                view.theme,
                modal.title,
                modal.message,
                modal.confirm_label,
                modal.cancel_label,
                modal.destructive,
                view.hovered == Some(&DiskHit::ModalConfirm),
                view.hovered == Some(&DiskHit::ModalCancel),
            );
            modal.focus.draw(canvas, confirm_r, cancel_r, s, view.theme);
            self.hit_zones
                .push((ui_to_hit(cancel_r), DiskHit::ModalCancel));
            self.hit_zones
                .push((ui_to_hit(confirm_r), DiskHit::ModalConfirm));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_analyze_view(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        view: &RenderView<'_>,
        x0: i32,
        y0: i32,
        w: i32,
        h: i32,
        s: f32,
        rad: f32,
        pad: i32,
        bg: Color,
        surface: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        _ok_col: Color,
        _warn_col: Color,
        _err_col: Color,
        hover_bg: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        ui_font: &str,
        mono_font: &str,
        base_sz: f32,
        sub_sz: f32,
        tiny_sz: f32,
        is_light: bool,
    ) {
        let gap = (8.0 * s).round() as i32;
        let toolbar_h = (44.0 * s).round() as i32;
        let btn_h = (28.0 * s).round() as i32;
        let btn_y = y0 + (toolbar_h - btn_h) / 2;

        // Top toolbar background & hairline
        canvas.fill_rect(
            x0 as f32,
            (y0 + toolbar_h - 1) as f32,
            w as f32,
            1.0,
            border,
        );

        // Up + Rescan buttons
        let mut cx = x0 + pad;
        let can_up = view
            .tree
            .and_then(|t| t.node(view.current_node))
            .and_then(|n| n.parent)
            .is_some();
        let up_w = (32.0 * s).round() as i32;
        let up_rect = HitRect {
            x: cx,
            y: btn_y,
            w: up_w,
            h: btn_h,
        };
        let up_hov = can_up && view.hovered == Some(&DiskHit::GoUp);
        canvas.fill_rounded_rect(
            up_rect.x as f32,
            up_rect.y as f32,
            up_rect.w as f32,
            up_rect.h as f32,
            rad,
            if up_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            up_rect.x as f32,
            up_rect.y as f32,
            up_rect.w as f32,
            up_rect.h as f32,
            rad,
            1.0,
            if up_hov { accent } else { border },
        );
        text.draw_text(
            canvas,
            "↑",
            up_rect.x,
            up_rect.y,
            up_rect.w,
            up_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: base_sz,
                bold: true,
                color: if can_up { text_pri } else { text_mut },
                align: TextAlign::Center,
            },
        );
        if can_up {
            self.hit_zones.push((up_rect, DiskHit::GoUp));
        }
        cx += up_w + (6.0 * s).round() as i32;

        let re_w = (32.0 * s).round() as i32;
        let re_rect = HitRect {
            x: cx,
            y: btn_y,
            w: re_w,
            h: btn_h,
        };
        let re_hov = view.hovered == Some(&DiskHit::Rescan);
        canvas.fill_rounded_rect(
            re_rect.x as f32,
            re_rect.y as f32,
            re_rect.w as f32,
            re_rect.h as f32,
            rad,
            if re_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            re_rect.x as f32,
            re_rect.y as f32,
            re_rect.w as f32,
            re_rect.h as f32,
            rad,
            1.0,
            if re_hov { accent } else { border },
        );
        text.draw_text(
            canvas,
            "↻",
            re_rect.x,
            re_rect.y,
            re_rect.w,
            re_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: base_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((re_rect, DiskHit::Rescan));
        cx += re_w + gap;

        // Right-aligned VizMode segmented toggle (Treemap | Sunburst)
        let seg_w = (82.0 * s).round() as i32;
        let toggle_w = seg_w * 2;
        let toggle_x = x0 + w - pad - toggle_w;
        canvas.fill_rounded_rect(
            toggle_x as f32,
            btn_y as f32,
            toggle_w as f32,
            btn_h as f32,
            rad,
            surface,
        );
        canvas.stroke_rounded_rect(
            toggle_x as f32,
            btn_y as f32,
            toggle_w as f32,
            btn_h as f32,
            rad,
            1.0,
            border,
        );
        for (i, (mode, key)) in [
            (VizMode::Treemap, "disk.viz.treemap"),
            (VizMode::Sunburst, "disk.viz.sunburst"),
        ]
        .into_iter()
        .enumerate()
        {
            let sr = HitRect {
                x: toggle_x + (i as i32) * seg_w,
                y: btn_y,
                w: seg_w,
                h: btn_h,
            };
            let hit = DiskHit::SetVizMode(mode);
            let active = view.viz_mode == mode;
            let hov = view.hovered == Some(&hit);
            if active {
                canvas.fill_rounded_rect(
                    (sr.x + 2) as f32,
                    (sr.y + 2) as f32,
                    (sr.w - 4) as f32,
                    (sr.h - 4) as f32,
                    (rad - 1.0).max(2.0),
                    accent,
                );
            } else if hov {
                canvas.fill_rounded_rect(
                    (sr.x + 2) as f32,
                    (sr.y + 2) as f32,
                    (sr.w - 4) as f32,
                    (sr.h - 4) as f32,
                    (rad - 1.0).max(2.0),
                    hover_bg,
                );
            }
            let lbl = vexel_i18n::t(key);
            text.draw_text(
                canvas,
                &lbl,
                sr.x,
                sr.y,
                sr.w,
                sr.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: active,
                    color: if active { accent_txt } else { text_sec },
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((sr, hit));
        }

        // Breadcrumb Path between toolbar buttons and viz toggle
        let bc_max_x = toggle_x - gap;
        if let Some(tree) = view.tree {
            let chain = tree.ancestors(view.current_node);
            // Keep tail segments if chain is long
            let start_idx = chain.len().saturating_sub(5);
            for (pos, &nid) in chain[start_idx..].iter().enumerate() {
                if cx + (40.0 * s) as i32 > bc_max_x {
                    break;
                }
                if pos > 0 {
                    let sep_w = (12.0 * s).round() as i32;
                    text.draw_text(
                        canvas,
                        "›",
                        cx,
                        btn_y,
                        sep_w,
                        btn_h,
                        TextStyle {
                            font_family: Some(ui_font),
                            monospace: false,
                            size: sub_sz,
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Center,
                        },
                    );
                    cx += sep_w;
                }
                let lbl = if nid == 0 {
                    tree.root_path.display().to_string()
                } else {
                    tree.node(nid)
                        .map(|n| n.label().into_owned())
                        .unwrap_or_default()
                };
                let is_last = nid == view.current_node;
                let style = TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: sub_sz * 0.94,
                    bold: is_last,
                    color: if is_last { text_pri } else { text_sec },
                    align: TextAlign::Center,
                };
                let tw = (text.measure_width(&lbl, style).ceil() as i32
                    + (14.0 * s).round() as i32)
                    .min((bc_max_x - cx).max(36));
                let rect = HitRect {
                    x: cx,
                    y: btn_y,
                    w: tw,
                    h: btn_h,
                };
                let hit = DiskHit::Breadcrumb(nid);
                if view.hovered == Some(&hit) && !is_last {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        rad,
                        hover_bg,
                    );
                }
                text.draw_text_ellipsized(
                    canvas,
                    &lbl,
                    rect.x + (5.0 * s).round() as i32,
                    rect.y,
                    (rect.w - (10.0 * s).round() as i32).max(16),
                    rect.h,
                    style,
                );
                if !is_last {
                    self.hit_zones.push((rect, hit));
                }
                cx += tw + (2.0 * s).round() as i32;
            }
        } else {
            let p_str = view.active_scan_root.display().to_string();
            text.draw_text_ellipsized(
                canvas,
                &p_str,
                cx,
                btn_y,
                (bc_max_x - cx).max(40),
                btn_h,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: sub_sz * 0.94,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
        }

        // -----------------------------------------------------------------
        // Visualization Area (top ~52%) + Table List (bottom ~48%)
        // -----------------------------------------------------------------
        let inner_x = x0 + pad;
        let inner_w = (w - pad * 2).max(180);
        let content_y = y0 + toolbar_h + pad;
        let content_h = (h - toolbar_h - pad * 2).max(160);
        let viz_h = ((content_h as f32) * 0.52).round() as i32;
        let table_y = content_y + viz_h + gap;
        let table_h = (content_h - viz_h - gap).max(90);

        let viz_box = HitRect {
            x: inner_x,
            y: content_y,
            w: inner_w,
            h: viz_h,
        };
        canvas.fill_rounded_rect(
            viz_box.x as f32,
            viz_box.y as f32,
            viz_box.w as f32,
            viz_box.h as f32,
            rad,
            surface,
        );
        canvas.stroke_rounded_rect(
            viz_box.x as f32,
            viz_box.y as f32,
            viz_box.w as f32,
            viz_box.h as f32,
            rad,
            1.0,
            border,
        );

        let palette = segment_palette(accent, is_light);

        if let Some(tree) = view.tree {
            let hover_bar_h = (22.0 * s).round() as i32;
            let plot_pad = (8.0 * s).round() as i32;
            let plot_x = viz_box.x + plot_pad;
            let plot_y = viz_box.y + plot_pad;
            let plot_w = (viz_box.w - plot_pad * 2).max(40);
            let plot_h = (viz_box.h - plot_pad - hover_bar_h - (4.0 * s).round() as i32).max(40);

            match view.viz_mode {
                VizMode::Treemap => {
                    let cells = compute_squarified_treemap(
                        tree,
                        view.current_node,
                        plot_x as f32,
                        plot_y as f32,
                        plot_w as f32,
                        plot_h as f32,
                    );
                    let inset = (1.5 * s).clamp(1.0, 2.5);
                    for cell in &cells {
                        let Some(node) = tree.node(cell.node_id) else {
                            continue;
                        };
                        let is_hov = view.hovered_node == Some(cell.node_id);
                        let is_sel = view.selected_node == Some(cell.node_id);
                        let base_col = palette[cell.color_idx % palette.len()];
                        let fill = if node.is_dir {
                            if is_hov {
                                base_col.with_alpha(235)
                            } else {
                                base_col.with_alpha(190)
                            }
                        } else if is_hov {
                            base_col.with_alpha(165)
                        } else {
                            base_col.with_alpha(120)
                        };
                        let rx = cell.x + inset;
                        let ry = cell.y + inset;
                        let rw = (cell.w - inset * 2.0).max(1.0);
                        let rh = (cell.h - inset * 2.0).max(1.0);
                        let cr = (4.0 * s).min(rw * 0.25).min(rh * 0.25);

                        canvas.fill_rounded_rect(rx, ry, rw, rh, cr, fill);
                        if is_sel || is_hov {
                            canvas.stroke_rounded_rect(
                                rx,
                                ry,
                                rw,
                                rh,
                                cr,
                                (1.8 * s).max(1.2),
                                if is_sel { text_pri } else { Color::WHITE },
                            );
                        } else {
                            canvas.stroke_rounded_rect(rx, ry, rw, rh, cr, 1.0, bg.with_alpha(110));
                        }

                        // Label inside cells big enough to read cleanly
                        if rw >= 54.0 * s && rh >= 24.0 * s {
                            let lbl_col = if is_light {
                                Color::rgba(18, 22, 32, 255)
                            } else {
                                Color::rgba(14, 16, 24, 255)
                            };
                            let lx = (rx + 5.0 * s).round() as i32;
                            let lw = (rw - 10.0 * s).round() as i32;
                            let name_txt = if node.is_dir {
                                format!("{}/", node.label())
                            } else {
                                node.label().into_owned()
                            };
                            text.draw_text_ellipsized(
                                canvas,
                                &name_txt,
                                lx,
                                (ry + 4.0 * s).round() as i32,
                                lw,
                                (16.0 * s).round() as i32,
                                TextStyle {
                                    font_family: Some(ui_font),
                                    monospace: false,
                                    size: tiny_sz,
                                    bold: true,
                                    color: lbl_col,
                                    align: TextAlign::Left,
                                },
                            );
                            if rh >= 40.0 * s {
                                let sz_txt = format_bytes(node.size_bytes);
                                text.draw_text_ellipsized(
                                    canvas,
                                    &sz_txt,
                                    lx,
                                    (ry + 20.0 * s).round() as i32,
                                    lw,
                                    (14.0 * s).round() as i32,
                                    TextStyle {
                                        font_family: Some(mono_font),
                                        monospace: true,
                                        size: tiny_sz * 0.88,
                                        bold: false,
                                        color: lbl_col.with_alpha(200),
                                        align: TextAlign::Left,
                                    },
                                );
                            }
                        }
                    }
                    self.treemap_cells = cells;
                }
                VizMode::Sunburst => {
                    let max_r = (plot_h.min(plot_w * 56 / 100) as f32 * 0.48).max(36.0);
                    let hub_r = (max_r * 0.30).max(24.0 * s);
                    let cx_f = plot_x as f32 + max_r + (18.0 * s);
                    let cy_f = plot_y as f32 + plot_h as f32 * 0.5;
                    let arcs = compute_sunburst_arcs(tree, view.current_node, hub_r, max_r, 3);

                    for arc in &arcs {
                        let base_col = palette[arc.color_idx % palette.len()];
                        let ring_alpha = match arc.ring {
                            0 => 225u8,
                            1 => 178u8,
                            _ => 136u8,
                        };
                        let is_hov = view.hovered_node == Some(arc.node_id);
                        let is_sel = view.selected_node == Some(arc.node_id);
                        let fill = if is_hov || is_sel {
                            base_col.with_alpha(255)
                        } else {
                            base_col.with_alpha(ring_alpha)
                        };
                        let pad_ang = if arc.sweep_angle > 0.04 { 0.008 } else { 0.0 };
                        canvas.fill_annular_sector(
                            cx_f,
                            cy_f,
                            arc.inner_r,
                            arc.outer_r,
                            arc.start_angle + pad_ang * 0.5,
                            (arc.sweep_angle - pad_ang).max(0.005),
                            fill,
                        );
                        if is_sel || is_hov {
                            canvas.stroke_annular_sector(
                                cx_f,
                                cy_f,
                                arc.inner_r,
                                arc.outer_r,
                                arc.start_angle + pad_ang * 0.5,
                                (arc.sweep_angle - pad_ang).max(0.005),
                                (1.8 * s).max(1.2),
                                if is_sel { text_pri } else { Color::WHITE },
                            );
                        }
                    }

                    // Center hub showing current folder name & total size
                    let hub_hov = view.hovered == Some(&DiskHit::VizHub);
                    canvas.fill_annular_sector(
                        cx_f,
                        cy_f,
                        0.0,
                        hub_r - 1.0,
                        0.0,
                        std::f32::consts::TAU,
                        if hub_hov { hover_bg } else { bg },
                    );
                    canvas.draw_arc(
                        cx_f,
                        cy_f,
                        hub_r - 1.0,
                        0.0,
                        std::f32::consts::TAU,
                        1.0,
                        if hub_hov { accent } else { border },
                    );
                    if let Some(cur) = tree.node(view.current_node) {
                        let hw = (hub_r * 1.75).round() as i32;
                        let hx = (cx_f - hw as f32 * 0.5).round() as i32;
                        let sz_s = format_bytes(cur.size_bytes);
                        text.draw_text(
                            canvas,
                            &sz_s,
                            hx,
                            (cy_f - 14.0 * s).round() as i32,
                            hw,
                            (16.0 * s).round() as i32,
                            TextStyle {
                                font_family: Some(mono_font),
                                monospace: true,
                                size: tiny_sz,
                                bold: true,
                                color: text_pri,
                                align: TextAlign::Center,
                            },
                        );
                        let sub_lbl = if cur.parent.is_some() {
                            format!("↑ {}", cur.label())
                        } else {
                            cur.label().into_owned()
                        };
                        text.draw_text_ellipsized(
                            canvas,
                            &sub_lbl,
                            hx,
                            (cy_f + 2.0 * s).round() as i32,
                            hw,
                            (14.0 * s).round() as i32,
                            TextStyle {
                                font_family: Some(ui_font),
                                monospace: false,
                                size: tiny_sz * 0.86,
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Center,
                            },
                        );
                    }

                    // Side legend of top items next to the sunburst ring
                    let leg_x = (cx_f + max_r + 22.0 * s).round() as i32;
                    let leg_w = (plot_x + plot_w - leg_x - (6.0 * s).round() as i32).max(0);
                    if leg_w >= (110.0 * s) as i32 {
                        if let Some(cur) = tree.node(view.current_node) {
                            let row_h = (22.0 * s).round() as i32;
                            let max_items = ((plot_h - (8.0 * s) as i32) / row_h).max(1) as usize;
                            let mut ly = plot_y + (4.0 * s).round() as i32;
                            let total = cur.size_bytes.max(1);
                            for (i, &cid) in cur.children.iter().take(max_items).enumerate() {
                                let Some(ch) = tree.node(cid) else { continue };
                                let dot = (9.0 * s).round();
                                canvas.fill_rounded_rect(
                                    leg_x as f32,
                                    ly as f32 + (row_h as f32 - dot) * 0.5,
                                    dot,
                                    dot,
                                    dot * 0.35,
                                    palette[i % palette.len()],
                                );
                                let pct = (ch.size_bytes as f64 / total as f64) * 100.0;
                                let sz = format!("{} ({:.0}%)", format_bytes(ch.size_bytes), pct);
                                let sz_w = (96.0 * s).round() as i32;
                                text.draw_text_ellipsized(
                                    canvas,
                                    &ch.label(),
                                    leg_x + (15.0 * s).round() as i32,
                                    ly,
                                    (leg_w - sz_w - (18.0 * s).round() as i32).max(24),
                                    row_h,
                                    TextStyle {
                                        font_family: Some(ui_font),
                                        monospace: false,
                                        size: tiny_sz,
                                        bold: view.hovered_node == Some(cid)
                                            || view.selected_node == Some(cid),
                                        color: if view.hovered_node == Some(cid) {
                                            accent
                                        } else {
                                            text_pri
                                        },
                                        align: TextAlign::Left,
                                    },
                                );
                                text.draw_text(
                                    canvas,
                                    &sz,
                                    leg_x + leg_w - sz_w,
                                    ly,
                                    sz_w,
                                    row_h,
                                    TextStyle {
                                        font_family: Some(mono_font),
                                        monospace: true,
                                        size: tiny_sz * 0.90,
                                        bold: false,
                                        color: text_sec,
                                        align: TextAlign::Right,
                                    },
                                );
                                ly += row_h;
                            }
                        }
                    }

                    self.sunburst_arcs = arcs;
                    self.sunburst_layout = Some(SunburstLayout {
                        cx: cx_f,
                        cy: cy_f,
                        hub_r,
                    });
                }
            }

            // Bottom hover inspection bar inside viz card
            let hb_y = viz_box.y + viz_box.h - hover_bar_h;
            canvas.fill_rect(
                (viz_box.x + 1) as f32,
                hb_y as f32,
                (viz_box.w - 2) as f32,
                1.0,
                border.with_alpha(150),
            );
            let inspect_id = view.hovered_node.or(view.selected_node);
            let inspect_txt = if let Some(id) = inspect_id {
                if let Some(n) = tree.node(id) {
                    let parent_sz = tree
                        .node(view.current_node)
                        .map(|p| p.size_bytes.max(1))
                        .unwrap_or(1);
                    let pct = (n.size_bytes as f64 / parent_sz as f64) * 100.0;
                    format!(
                        "{}  ·  {} ({}%)  ·  {} {}",
                        tree.full_path(id).unwrap_or_default().display(),
                        format_bytes(n.size_bytes),
                        format_decimal(pct, 1),
                        n.item_count,
                        vexel_i18n::t("disk.col.items")
                    )
                } else {
                    vexel_i18n::t("disk.viz.hint")
                }
            } else {
                vexel_i18n::t("disk.viz.hint")
            };
            text.draw_text_ellipsized(
                canvas,
                &inspect_txt,
                viz_box.x + (10.0 * s).round() as i32,
                hb_y + 1,
                viz_box.w - (20.0 * s).round() as i32,
                hover_bar_h - 1,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: tiny_sz * 0.92,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
        } else {
            let empty_msg = if view.scanning.is_some() {
                vexel_i18n::t("disk.status.scanning_initial")
            } else {
                vexel_i18n::t("disk.empty")
            };
            text.draw_text(
                canvas,
                &empty_msg,
                viz_box.x,
                viz_box.y,
                viz_box.w,
                viz_box.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
        }

        // -----------------------------------------------------------------
        // Bottom Directory / File Table
        // -----------------------------------------------------------------
        let tbl = HitRect {
            x: inner_x,
            y: table_y,
            w: inner_w,
            h: table_h,
        };
        self.table_rect = Some(tbl);
        canvas.fill_rounded_rect(
            tbl.x as f32,
            tbl.y as f32,
            tbl.w as f32,
            tbl.h as f32,
            rad,
            surface,
        );
        canvas.stroke_rounded_rect(
            tbl.x as f32,
            tbl.y as f32,
            tbl.w as f32,
            tbl.h as f32,
            rad,
            1.0,
            border,
        );

        let hdr_h = (26.0 * s).round() as i32;
        let row_h = (28.0 * s).round() as i32;
        canvas.fill_rect(
            (tbl.x + 1) as f32,
            (tbl.y + hdr_h) as f32,
            (tbl.w - 2) as f32,
            1.0,
            border,
        );

        let sb_space = (14.0 * s).round() as i32;
        let usable_w = (tbl.w - sb_space - (16.0 * s).round() as i32).max(160);
        let col_items_w = (72.0 * s).round() as i32;
        let col_size_w = (88.0 * s).round() as i32;
        let col_bar_w = (128.0 * s).round() as i32;
        let col_name_w = (usable_w - col_items_w - col_size_w - col_bar_w).max(80);
        let col_name_x = tbl.x + (10.0 * s).round() as i32;
        let col_bar_x = col_name_x + col_name_w;
        let col_size_x = col_bar_x + col_bar_w;
        let col_items_x = col_size_x + col_size_w;

        let hdr_style = |align| TextStyle {
            font_family: Some(ui_font),
            monospace: false,
            size: tiny_sz,
            bold: true,
            color: text_mut,
            align,
        };
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.col.name"),
            col_name_x,
            tbl.y,
            col_name_w,
            hdr_h,
            hdr_style(TextAlign::Left),
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.col.share"),
            col_bar_x,
            tbl.y,
            col_bar_w,
            hdr_h,
            hdr_style(TextAlign::Left),
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.col.size"),
            col_size_x,
            tbl.y,
            col_size_w,
            hdr_h,
            hdr_style(TextAlign::Right),
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.col.items"),
            col_items_x,
            tbl.y,
            col_items_w,
            hdr_h,
            hdr_style(TextAlign::Right),
        );

        let body_y0 = tbl.y + hdr_h + 2;
        let body_avail = (tbl.h - hdr_h - 4).max(row_h);
        let vis_rows = (body_avail / row_h).max(1) as usize;
        self.visible_rows = vis_rows;
        self.page_rows = vis_rows;
        self.row_step = row_h as f32;

        if let Some(tree) = view.tree {
            if let Some(cur) = tree.node(view.current_node) {
                let total_rows = cur.children.len();
                let parent_bytes = cur.size_bytes.max(1);
                let scroll = view.scroll_row.min(total_rows.saturating_sub(vis_rows));

                for (vis_idx, &cid) in cur.children.iter().skip(scroll).take(vis_rows).enumerate() {
                    let Some(child) = tree.node(cid) else {
                        continue;
                    };
                    let ry = body_y0 + (vis_idx as i32) * row_h;
                    let rect = HitRect {
                        x: tbl.x + 2,
                        y: ry,
                        w: tbl.w - sb_space - 4,
                        h: row_h,
                    };
                    let hit = DiskHit::TableRow(cid);
                    let is_sel = view.selected_node == Some(cid);
                    let is_hov = view.hovered == Some(&hit) || view.hovered_node == Some(cid);
                    let is_removing = view.is_removing(cid);

                    if is_sel {
                        canvas.fill_rounded_rect(
                            rect.x as f32,
                            rect.y as f32,
                            rect.w as f32,
                            rect.h as f32,
                            (4.0 * s).clamp(2.0, 6.0),
                            accent.with_alpha(44),
                        );
                    } else if is_hov {
                        canvas.fill_rounded_rect(
                            rect.x as f32,
                            rect.y as f32,
                            rect.w as f32,
                            rect.h as f32,
                            (4.0 * s).clamp(2.0, 6.0),
                            hover_bg,
                        );
                    }

                    let col_idx = scroll + vis_idx;
                    let swatch_col = palette[col_idx % palette.len()];
                    let dot = (8.0 * s).round();
                    canvas.fill_rounded_rect(
                        col_name_x as f32,
                        ry as f32 + (row_h as f32 - dot) * 0.5,
                        dot,
                        dot,
                        if child.is_dir { dot * 0.3 } else { dot * 0.5 },
                        swatch_col,
                    );

                    let name_lbl = if child.is_dir {
                        format!("{}/", child.label())
                    } else {
                        child.label().into_owned()
                    };
                    text.draw_text_ellipsized(
                        canvas,
                        &name_lbl,
                        col_name_x + (14.0 * s).round() as i32,
                        ry,
                        (col_name_w - (20.0 * s).round() as i32).max(32),
                        row_h,
                        TextStyle {
                            font_family: Some(ui_font),
                            monospace: false,
                            size: sub_sz * 0.94,
                            bold: child.is_dir || is_sel,
                            color: if is_removing {
                                text_mut
                            } else if is_sel {
                                accent
                            } else {
                                text_pri
                            },
                            align: TextAlign::Left,
                        },
                    );
                    self.hit_zones.push((rect, hit));

                    if is_removing {
                        text.draw_text_ellipsized(
                            canvas,
                            &vexel_i18n::t("disk.status.removing_row"),
                            col_bar_x,
                            ry,
                            col_bar_w + col_size_w + col_items_w,
                            row_h,
                            TextStyle {
                                font_family: Some(ui_font),
                                monospace: false,
                                size: tiny_sz,
                                bold: false,
                                color: text_mut,
                                align: TextAlign::Left,
                            },
                        );
                        continue;
                    }

                    // Proportion bar + percentage
                    let frac =
                        (child.size_bytes as f64 / parent_bytes as f64).clamp(0.0, 1.0) as f32;
                    let bw = (col_bar_w - (42.0 * s).round() as i32).max(24) as f32;
                    let bh = (6.0 * s).max(4.0);
                    let by = ry as f32 + (row_h as f32 - bh) * 0.5;
                    canvas.fill_rounded_rect(col_bar_x as f32, by, bw, bh, bh * 0.5, bg);
                    canvas.fill_rounded_rect(
                        col_bar_x as f32,
                        by,
                        (bw * frac).max(if child.size_bytes > 0 { 2.0 } else { 0.0 }),
                        bh,
                        bh * 0.5,
                        swatch_col,
                    );
                    let pct_s = format!("{:4.1}%", frac * 100.0);
                    text.draw_text(
                        canvas,
                        &pct_s,
                        col_bar_x + bw.round() as i32 + (4.0 * s).round() as i32,
                        ry,
                        (36.0 * s).round() as i32,
                        row_h,
                        TextStyle {
                            font_family: Some(mono_font),
                            monospace: true,
                            size: tiny_sz * 0.90,
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Right,
                        },
                    );

                    let sz_s = format_bytes(child.size_bytes);
                    text.draw_text(
                        canvas,
                        &sz_s,
                        col_size_x,
                        ry,
                        col_size_w,
                        row_h,
                        TextStyle {
                            font_family: Some(mono_font),
                            monospace: true,
                            size: tiny_sz,
                            bold: is_sel,
                            color: text_pri,
                            align: TextAlign::Right,
                        },
                    );

                    let items_s = if child.is_dir {
                        child.item_count.to_string()
                    } else {
                        "—".to_string()
                    };
                    text.draw_text(
                        canvas,
                        &items_s,
                        col_items_x,
                        ry,
                        col_items_w,
                        row_h,
                        TextStyle {
                            font_family: Some(mono_font),
                            monospace: true,
                            size: tiny_sz * 0.92,
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Right,
                        },
                    );
                }

                if total_rows > vis_rows {
                    let sb_w = (7.0 * s).clamp(5.0, 10.0);
                    let metrics = ScrollbarMetrics::compute(
                        (tbl.x + tbl.w) as f32 - sb_w - (4.0 * s),
                        body_y0 as f32,
                        sb_w,
                        body_avail as f32,
                        total_rows,
                        vis_rows,
                        scroll,
                        24.0 * s,
                    );
                    if let Some(m) = metrics {
                        m.render(
                            canvas,
                            view.list_sb_hovered,
                            view.list_sb_dragging,
                            view.theme,
                        );
                        self.list_scrollbar = Some(m);
                    }
                }
            }
        }
    }

    /// Lays out `total` cards of height `card_h` below each other in `area`, with a scrollbar
    /// when they do not all fit. Returns the first card to draw, how many, and their width.
    #[allow(clippy::too_many_arguments)]
    fn lay_out_cards(
        &mut self,
        canvas: &mut Canvas,
        view: &RenderView<'_>,
        area: HitRect,
        card_h: i32,
        gap: i32,
        total: usize,
        s: f32,
    ) -> (usize, usize, i32) {
        let fit = ((area.h + gap) / (card_h + gap)).max(1) as usize;
        let first = view.card_scroll.min(total.saturating_sub(fit));
        self.table_rect = Some(area);
        self.page_rows = fit;
        self.row_step = (card_h + gap) as f32;
        let bar_w = (7.0 * s).clamp(5.0, 10.0);
        let Some(bar) = ScrollbarMetrics::compute(
            (area.x + area.w) as f32 - bar_w,
            area.y as f32,
            bar_w,
            area.h as f32,
            total,
            fit,
            first,
            24.0 * s,
        ) else {
            return (first, fit, area.w);
        };
        bar.render(
            canvas,
            view.list_sb_hovered,
            view.list_sb_dragging,
            view.theme,
        );
        self.list_scrollbar = Some(bar);
        (first, fit, area.w - (bar_w + 7.0 * s).round() as i32)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_cleanup_view(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        view: &RenderView<'_>,
        x0: i32,
        y0: i32,
        w: i32,
        h: i32,
        s: f32,
        rad: f32,
        pad: i32,
        bg: Color,
        surface: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        ok_col: Color,
        warn_col: Color,
        _err_col: Color,
        hover_bg: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        ui_font: &str,
        mono_font: &str,
        title_sz: f32,
        sub_sz: f32,
        tiny_sz: f32,
    ) {
        let mut y = y0 + pad;
        let inner_w = (w - pad * 2).max(240);
        let gap = (8.0 * s).round() as i32;
        let busy = view.cleanup_busy.is_some();

        // Header + Refresh button
        let title_h = (28.0 * s).round() as i32;
        let ref_w = (128.0 * s).round() as i32;
        let ref_rect = HitRect {
            x: x0 + pad + inner_w - ref_w,
            y,
            w: ref_w,
            h: title_h,
        };
        let ref_hov = !busy && view.hovered == Some(&DiskHit::RefreshCleanup);
        canvas.fill_rounded_rect(
            ref_rect.x as f32,
            ref_rect.y as f32,
            ref_rect.w as f32,
            ref_rect.h as f32,
            rad,
            if ref_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            ref_rect.x as f32,
            ref_rect.y as f32,
            ref_rect.w as f32,
            ref_rect.h as f32,
            rad,
            1.0,
            if ref_hov { accent } else { border },
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.clean.refresh"),
            ref_rect.x,
            ref_rect.y,
            ref_rect.w,
            ref_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: true,
                color: if busy { text_mut } else { text_pri },
                align: TextAlign::Center,
            },
        );
        if !busy {
            self.hit_zones.push((ref_rect, DiskHit::RefreshCleanup));
        }

        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.clean.title"),
            x0 + pad,
            y,
            (inner_w - ref_w - gap).max(120),
            title_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        y += title_h + (4.0 * s).round() as i32;

        let sub = vexel_i18n::t("disk.clean.subtitle");
        text.draw_text_ellipsized(
            canvas,
            &sub,
            x0 + pad,
            y,
            inner_w,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: false,
                color: text_mut,
                align: TextAlign::Left,
            },
        );
        y += (26.0 * s).round() as i32;

        // Cleanup target cards
        let card_h = (58.0 * s).round() as i32;
        let max_size = view
            .cleanup_entries
            .iter()
            .map(|e| e.size_bytes)
            .max()
            .unwrap_or(1)
            .max(1);

        let area = HitRect {
            x: x0 + pad,
            y,
            w: inner_w,
            h: y0 + h - pad - y,
        };
        let total = view.cleanup_entries.len();
        let (first, count, inner_w) = self.lay_out_cards(canvas, view, area, card_h, gap, total, s);
        for entry in view.cleanup_entries.iter().skip(first).take(count) {
            let rect = HitRect {
                x: x0 + pad,
                y,
                w: inner_w,
                h: card_h,
            };
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                rad,
                surface,
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                rad,
                1.0,
                border,
            );

            let btn_w = (108.0 * s).round() as i32;
            let btn_h = (28.0 * s).round() as i32;
            let btn_rect = HitRect {
                x: rect.x + rect.w - btn_w - (12.0 * s).round() as i32,
                y: rect.y + (rect.h - btn_h) / 2,
                w: btn_w,
                h: btn_h,
            };
            let can_clean = !busy && entry.can_clean();
            let hit = DiskHit::RunCleanup(entry.kind);
            let hov = can_clean && view.hovered == Some(&hit);
            canvas.fill_rounded_rect(
                btn_rect.x as f32,
                btn_rect.y as f32,
                btn_rect.w as f32,
                btn_rect.h as f32,
                rad,
                if !can_clean {
                    bg
                } else if hov {
                    accent.with_alpha(230)
                } else {
                    accent
                },
            );
            if !can_clean {
                canvas.stroke_rounded_rect(
                    btn_rect.x as f32,
                    btn_rect.y as f32,
                    btn_rect.w as f32,
                    btn_rect.h as f32,
                    rad,
                    1.0,
                    border,
                );
            }
            let btn_lbl = if entry.kind == CleanupKind::NixStore {
                vexel_i18n::t("disk.clean.btn_gc")
            } else {
                vexel_i18n::t("disk.clean.btn_clean")
            };
            text.draw_text(
                canvas,
                &btn_lbl,
                btn_rect.x,
                btn_rect.y,
                btn_rect.w,
                btn_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: true,
                    color: if can_clean { accent_txt } else { text_mut },
                    align: TextAlign::Center,
                },
            );
            if can_clean {
                self.hit_zones.push((btn_rect, hit));
            }

            let size_w = (96.0 * s).round() as i32;
            let size_x = btn_rect.x - size_w - (12.0 * s).round() as i32;
            let size_str = if entry.available {
                format_bytes(entry.size_bytes)
            } else {
                "—".to_string()
            };
            let sz_col = if entry.size_bytes >= 512 * 1024 * 1024 {
                warn_col
            } else if entry.size_bytes == 0 {
                ok_col
            } else {
                text_pri
            };
            text.draw_text(
                canvas,
                &size_str,
                size_x,
                rect.y,
                size_w,
                rect.h,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: sub_sz,
                    bold: true,
                    color: sz_col,
                    align: TextAlign::Right,
                },
            );

            let tx = rect.x + (12.0 * s).round() as i32;
            let tw = (size_x - tx - (12.0 * s).round() as i32).max(80);
            let title = vexel_i18n::t(entry.kind.title_key());
            let title_line = if entry.kind.needs_root() {
                format!("{title}  ·  {} (admin)", entry.detail)
            } else {
                format!("{title}  ·  {}", entry.detail)
            };
            text.draw_text_ellipsized(
                canvas,
                &title_line,
                tx,
                rect.y + (8.0 * s).round() as i32,
                tw,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let desc = vexel_i18n::t(entry.kind.desc_key());
            text.draw_text_ellipsized(
                canvas,
                &desc,
                tx,
                rect.y + (26.0 * s).round() as i32,
                tw,
                (16.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz * 0.94,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );

            // Subtle size proportion bar along bottom of card
            let bar_y = (rect.y + rect.h - (8.0 * s).round() as i32) as f32;
            let bar_h = (3.0 * s).max(2.0);
            let frac = (entry.size_bytes as f64 / max_size as f64).clamp(0.0, 1.0) as f32;
            canvas.fill_rounded_rect(tx as f32, bar_y, tw as f32, bar_h, bar_h * 0.5, bg);
            if entry.size_bytes > 0 {
                canvas.fill_rounded_rect(
                    tx as f32,
                    bar_y,
                    (tw as f32 * frac).max(3.0),
                    bar_h,
                    bar_h * 0.5,
                    if entry.kind == CleanupKind::NixStore {
                        accent
                    } else {
                        warn_col
                    },
                );
            }

            y += card_h + gap;
        }
    }
}

fn ui_to_hit(r: UiRect) -> HitRect {
    HitRect {
        x: r.x.round() as i32,
        y: r.y.round() as i32,
        w: r.w.round() as i32,
        h: r.h.round() as i32,
    }
}

fn segment_palette(accent: Color, is_light: bool) -> [Color; 10] {
    if is_light {
        [
            accent,
            Color::rgba(74, 158, 134, 255),
            Color::rgba(214, 148, 72, 255),
            Color::rgba(154, 114, 206, 255),
            Color::rgba(216, 102, 120, 255),
            Color::rgba(82, 156, 202, 255),
            Color::rgba(132, 178, 92, 255),
            Color::rgba(210, 124, 174, 255),
            Color::rgba(196, 168, 74, 255),
            Color::rgba(116, 148, 178, 255),
        ]
    } else {
        [
            accent,
            Color::rgba(129, 200, 190, 255), // teal
            Color::rgba(239, 159, 118, 255), // peach
            Color::rgba(202, 158, 230, 255), // mauve
            Color::rgba(166, 209, 137, 255), // green
            Color::rgba(231, 130, 132, 255), // red
            Color::rgba(229, 200, 144, 255), // yellow
            Color::rgba(153, 209, 219, 255), // sky
            Color::rgba(244, 184, 228, 255), // pink
            Color::rgba(186, 187, 241, 255), // lavender
        ]
    }
}

impl DiskRenderer {
    #[allow(clippy::too_many_arguments)]
    fn render_snapshots_view(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        view: &RenderView<'_>,
        x0: i32,
        y0: i32,
        w: i32,
        h: i32,
        s: f32,
        rad: f32,
        pad: i32,
        surface: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        err_col: Color,
        hover_bg: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        ui_font: &str,
        mono_font: &str,
        title_sz: f32,
        sub_sz: f32,
        tiny_sz: f32,
    ) {
        let mut y = y0 + pad;
        let inner_w = (w - pad * 2).max(200);
        let title_h = (30.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;
        let busy = view.cleanup_busy.is_some();

        let ref_w = (104.0 * s).round() as i32;
        let create_w = (156.0 * s).round() as i32;

        let ref_rect = HitRect {
            x: x0 + w - pad - ref_w,
            y,
            w: ref_w,
            h: title_h,
        };
        let create_rect = HitRect {
            x: ref_rect.x - gap - create_w,
            y,
            w: create_w,
            h: title_h,
        };

        let ref_hov = !busy && view.hovered == Some(&DiskHit::RefreshSnapshots);
        canvas.fill_rounded_rect(
            ref_rect.x as f32,
            ref_rect.y as f32,
            ref_rect.w as f32,
            ref_rect.h as f32,
            rad,
            if ref_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            ref_rect.x as f32,
            ref_rect.y as f32,
            ref_rect.w as f32,
            ref_rect.h as f32,
            rad,
            1.0,
            border,
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.snap.btn_refresh"),
            ref_rect.x,
            ref_rect.y,
            ref_rect.w,
            ref_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: false,
                color: if busy { text_mut } else { text_pri },
                align: TextAlign::Center,
            },
        );
        if !busy {
            self.hit_zones.push((ref_rect, DiskHit::RefreshSnapshots));
        }

        let cr_hov = !busy && view.hovered == Some(&DiskHit::CreateSnapshot);
        canvas.fill_rounded_rect(
            create_rect.x as f32,
            create_rect.y as f32,
            create_rect.w as f32,
            create_rect.h as f32,
            rad,
            if cr_hov {
                accent.with_alpha(230)
            } else {
                accent
            },
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.snap.btn_create"),
            create_rect.x,
            create_rect.y,
            create_rect.w,
            create_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: true,
                color: accent_txt,
                align: TextAlign::Center,
            },
        );
        if !busy {
            self.hit_zones.push((create_rect, DiskHit::CreateSnapshot));
        }

        text.draw_text(
            canvas,
            &vexel_i18n::t("disk.snap.title"),
            x0 + pad,
            y,
            (inner_w - ref_w - create_w - gap * 2).max(100),
            title_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        y += title_h + (4.0 * s).round() as i32;

        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("disk.snap.subtitle"),
            x0 + pad,
            y,
            inner_w,
            (20.0 * s).round() as i32,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        y += (26.0 * s).round() as i32;

        if !view.snapshots_loaded {
            text.draw_text(
                canvas,
                &vexel_i18n::t("disk.snap.loading"),
                x0 + pad,
                y + (12.0 * s).round() as i32,
                inner_w,
                (24.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
            return;
        }

        if view.snapshots.is_empty() {
            let hint = vexel_i18n::t("disk.snap.empty");
            let style = TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            };
            let hint_w = inner_w - (24.0 * s).round() as i32;
            let hint_h = text.measure_wrapped_height(&hint, hint_w, 1.4, style);
            let card_h = (64.0 * s).round().max(hint_h as f32 + 24.0 * s) as i32;
            canvas.fill_rounded_rect(
                (x0 + pad) as f32,
                y as f32,
                inner_w as f32,
                card_h as f32,
                rad,
                surface,
            );
            canvas.stroke_rounded_rect(
                (x0 + pad) as f32,
                y as f32,
                inner_w as f32,
                card_h as f32,
                rad,
                1.0,
                border,
            );
            text.draw_text_wrapped(
                canvas,
                &hint,
                x0 + pad + (12.0 * s).round() as i32,
                y + (card_h - hint_h) / 2,
                hint_w,
                hint_h.max(1),
                1.4,
                style,
            );
            return;
        }

        let row_h = (48.0 * s).round() as i32;
        let btn_w = (76.0 * s).round() as i32;
        let btn_h = (26.0 * s).round() as i32;
        let row_gap = (6.0 * s).round() as i32;
        let area = HitRect {
            x: x0 + pad,
            y,
            w: inner_w,
            h: y0 + h - pad - y,
        };
        let total = view.snapshots.len();
        let (first, count, inner_w) =
            self.lay_out_cards(canvas, view, area, row_h, row_gap, total, s);

        for snap in view.snapshots.iter().skip(first).take(count) {
            canvas.fill_rounded_rect(
                (x0 + pad) as f32,
                y as f32,
                inner_w as f32,
                row_h as f32,
                rad,
                surface,
            );
            canvas.stroke_rounded_rect(
                (x0 + pad) as f32,
                y as f32,
                inner_w as f32,
                row_h as f32,
                rad,
                1.0,
                border,
            );

            let del_rect = HitRect {
                x: x0 + pad + inner_w - (10.0 * s).round() as i32 - btn_w,
                y: y + (row_h - btn_h) / 2,
                w: btn_w,
                h: btn_h,
            };
            let open_rect = HitRect {
                x: del_rect.x - gap - btn_w,
                y: del_rect.y,
                w: btn_w,
                h: btn_h,
            };

            let open_hit = DiskHit::OpenSnapshot(snap.path.clone());
            let open_hov = !busy && view.hovered == Some(&open_hit);
            canvas.fill_rounded_rect(
                open_rect.x as f32,
                open_rect.y as f32,
                open_rect.w as f32,
                open_rect.h as f32,
                rad * 0.8,
                if open_hov { accent } else { hover_bg },
            );
            text.draw_text(
                canvas,
                &vexel_i18n::t("disk.snap.btn_open"),
                open_rect.x,
                open_rect.y,
                open_rect.w,
                open_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: false,
                    color: if open_hov { accent_txt } else { text_pri },
                    align: TextAlign::Center,
                },
            );
            if !busy {
                self.hit_zones.push((open_rect, open_hit));
            }

            let del_hit = DiskHit::DeleteSnapshot(snap.id);
            let del_hov = !busy && view.hovered == Some(&del_hit);
            canvas.fill_rounded_rect(
                del_rect.x as f32,
                del_rect.y as f32,
                del_rect.w as f32,
                del_rect.h as f32,
                rad * 0.8,
                if del_hov { err_col } else { hover_bg },
            );
            text.draw_text(
                canvas,
                &vexel_i18n::t("disk.snap.btn_delete"),
                del_rect.x,
                del_rect.y,
                del_rect.w,
                del_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: false,
                    color: if del_hov { accent_txt } else { err_col },
                    align: TextAlign::Center,
                },
            );
            if !busy {
                self.hit_zones.push((del_rect, del_hit));
            }

            let text_w = (open_rect.x - (x0 + pad + (12.0 * s).round() as i32) - gap).max(80);
            let headline = if snap.description.is_empty() {
                format!("#{} — {}", snap.id, snap.date)
            } else {
                format!("#{} — {}", snap.id, snap.description)
            };
            text.draw_text_ellipsized(
                canvas,
                &headline,
                x0 + pad + (12.0 * s).round() as i32,
                y + (5.0 * s).round() as i32,
                text_w,
                (20.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let meta_line = if snap.cleanup.is_empty() {
                snap.date.clone()
            } else {
                format!("{}  ·  {}", snap.date, snap.cleanup)
            };
            text.draw_text_ellipsized(
                canvas,
                &meta_line,
                x0 + pad + (12.0 * s).round() as i32,
                y + (25.0 * s).round() as i32,
                text_w,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );

            y += row_h + row_gap;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::DiskNode;

    /// Theme, text engine, canvas and renderer for drawing without a display.
    struct Stage {
        theme: Theme,
        text: TextEngine,
        canvas: Canvas,
        renderer: DiskRenderer,
        root: PathBuf,
        tree: DiskTree,
    }

    impl Stage {
        fn new(w: u32, h: u32) -> Self {
            vexel_i18n::init();
            let theme_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../themes/catppuccin-mocha.toml");
            let node = |name: &str, is_dir, size, items, parent, children| DiskNode {
                name: name.into(),
                is_dir,
                size_bytes: size,
                item_count: items,
                parent,
                children,
            };
            Self {
                theme: Theme::from_file(theme_path).expect("load test theme"),
                text: TextEngine::new(),
                canvas: Canvas::new(w, h).expect("alloc canvas"),
                renderer: DiskRenderer::new(),
                root: PathBuf::from("/home/demo"),
                tree: DiskTree {
                    root_path: PathBuf::from("/home/demo"),
                    nodes: vec![
                        node("demo", true, 10_000_000, 3, None, vec![1, 2]),
                        node("Projects", true, 7_000_000, 2, Some(0), vec![3]),
                        node("archive.tar.zst", false, 3_000_000, 1, Some(0), vec![]),
                        node("target", true, 7_000_000, 1, Some(1), vec![]),
                    ],
                    scan_duration_ms: 12,
                    skipped_errors: 0,
                },
            }
        }

        /// Draws the view after `change` adjusted it.
        fn draw(&mut self, change: impl FnOnce(&mut RenderView<'_>)) {
            self.draw_with(&Extras::default(), change);
        }

        fn draw_with(&mut self, extras: &Extras, change: impl FnOnce(&mut RenderView<'_>)) {
            let mut view = RenderView {
                theme: &self.theme,
                tab: DiskTab::Analyze,
                viz_mode: VizMode::Treemap,
                volumes: &[],
                home_path: Some(&self.root),
                active_scan_root: &self.root,
                tree: Some(&self.tree),
                current_node: 0,
                selected_node: Some(1),
                hovered_node: Some(1),
                scroll_row: 0,
                card_scroll: 0,
                hovered: None,
                focused: None,
                scanning: None,
                cleanup_entries: &extras.cleanup,
                cleanup_busy: None,
                cleanup_elapsed_secs: 0.0,
                removing: &extras.removing,
                removing_label: None,
                removing_elapsed_secs: 0.0,
                snapshots: &extras.snapshots,
                snapshots_loaded: true,
                status_msg: "",
                status_is_err: false,
                list_sb_hovered: false,
                list_sb_dragging: false,
                modal: None,
            };
            change(&mut view);
            self.renderer
                .render(&mut self.canvas, &mut self.text, &view, 1.0);
        }

        fn offers(&self, wanted: &DiskHit) -> bool {
            self.renderer.hit_zones.iter().any(|(_, hit)| hit == wanted)
        }
    }

    #[derive(Default)]
    struct Extras {
        cleanup: Vec<CleanupEntry>,
        snapshots: Vec<HomeSnapshot>,
        removing: Vec<usize>,
    }

    #[test]
    fn renders_treemap_sunburst_and_cleanup_views_cleanly() {
        let mut stage = Stage::new(1060, 680);
        let extras = Extras {
            cleanup: vec![CleanupEntry {
                kind: CleanupKind::Trash,
                size_bytes: 128 * 1024 * 1024,
                detail: "~/.local/share/Trash".into(),
                available: true,
            }],
            ..Extras::default()
        };
        stage.draw(|_| {});
        assert_eq!(stage.renderer.treemap_cells.len(), 2);
        stage.draw(|v| v.viz_mode = VizMode::Sunburst);
        assert!(!stage.renderer.sunburst_arcs.is_empty());
        assert!(stage.renderer.sunburst_layout.is_some());
        stage.draw_with(&extras, |v| v.tab = DiskTab::Cleanup);
        assert!(stage.offers(&DiskHit::RunCleanup(CleanupKind::Trash)));
        stage.draw(|v| v.tab = DiskTab::Snapshots);
    }

    #[test]
    fn every_snapshot_and_cleanup_card_can_be_reached() {
        let mut stage = Stage::new(720, 460);
        let extras = Extras {
            cleanup: CleanupKind::ALL
                .iter()
                .map(|&kind| CleanupEntry {
                    kind,
                    size_bytes: 1 << 30,
                    detail: String::new(),
                    available: true,
                })
                .collect(),
            snapshots: (1..=30)
                .rev()
                .map(|id| HomeSnapshot {
                    id,
                    date: "2026-12-14 10:00:00".into(),
                    description: String::new(),
                    cleanup: "timeline".into(),
                    path: PathBuf::from(format!("/home/.snapshots/{id}/snapshot")),
                })
                .collect(),
            ..Extras::default()
        };
        let snapshot = |id| DiskHit::DeleteSnapshot(id);
        stage.draw_with(&extras, |v| v.tab = DiskTab::Snapshots);
        assert!(stage.offers(&snapshot(30)) && !stage.offers(&snapshot(1)));
        let bar = stage.renderer.list_scrollbar.expect("a scrollbar");
        assert_eq!(bar.max_offset, 30 - stage.renderer.page_rows);
        // Scrolling page by page shows every one of them, all above the footer.
        let mut seen = std::collections::BTreeSet::new();
        let footer_y = stage.renderer.footer_rect.unwrap().1;
        for first in (0..30).step_by(stage.renderer.page_rows) {
            stage.draw_with(&extras, |v| {
                v.tab = DiskTab::Snapshots;
                v.card_scroll = first;
            });
            for (rect, hit) in &stage.renderer.hit_zones {
                if let DiskHit::DeleteSnapshot(id) = hit {
                    assert!(rect.y + rect.h <= footer_y);
                    seen.insert(*id);
                }
            }
        }
        assert_eq!(seen.len(), 30);

        let last = DiskHit::RunCleanup(*CleanupKind::ALL.last().unwrap());
        stage.draw_with(&extras, |v| v.tab = DiskTab::Cleanup);
        assert!(!stage.offers(&last));
        stage.draw_with(&extras, |v| {
            v.tab = DiskTab::Cleanup;
            v.card_scroll = usize::MAX;
        });
        assert!(stage.offers(&last));
    }

    #[test]
    fn the_cleanup_button_with_the_keyboard_has_a_ring() {
        let mut stage = Stage::new(1060, 680);
        let extras = Extras {
            cleanup: vec![CleanupEntry {
                kind: CleanupKind::Trash,
                size_bytes: 1 << 20,
                detail: String::new(),
                available: true,
            }],
            ..Extras::default()
        };
        static CLEAN: DiskHit = DiskHit::RunCleanup(CleanupKind::Trash);
        stage.draw_with(&extras, |v| v.tab = DiskTab::Cleanup);
        let plain = stage.canvas.as_rgba_bytes().to_vec();
        stage.draw_with(&extras, |v| {
            v.tab = DiskTab::Cleanup;
            v.focused = Some(&CLEAN);
        });
        assert_ne!(stage.canvas.as_rgba_bytes(), plain);
        // While something runs the button is off, and so is its ring.
        let mut busy = |focused| {
            stage.draw_with(&extras, |v| {
                v.tab = DiskTab::Cleanup;
                v.cleanup_busy = Some("…");
                v.focused = focused;
            });
            stage.canvas.as_rgba_bytes().to_vec()
        };
        assert_eq!(busy(Some(&CLEAN)), busy(None));
    }

    #[test]
    fn an_entry_being_removed_cannot_be_removed_again() {
        let mut stage = Stage::new(1060, 680);
        let extras = Extras {
            removing: vec![1],
            ..Extras::default()
        };
        stage.draw_with(&extras, |_| {});
        assert!(!stage.offers(&DiskHit::DeletePerm));
        assert!(!stage.offers(&DiskHit::MoveToTrash));
        // Its row can still be selected, and so can the others.
        assert!(stage.offers(&DiskHit::TableRow(1)));
        stage.draw_with(&extras, |v| v.selected_node = Some(2));
        assert!(stage.offers(&DiskHit::DeletePerm));
        // What lies inside goes with it.
        stage.draw_with(&extras, |v| {
            v.current_node = 1;
            v.selected_node = Some(3);
        });
        assert!(!stage.offers(&DiskHit::DeletePerm));
    }
}
