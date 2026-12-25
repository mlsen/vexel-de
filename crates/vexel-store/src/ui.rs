use vexel_protocol::{Appearance, Theme};
use vexel_ui::{
    draw_confirm_modal, draw_focus_ring, draw_spinner, Canvas, Color, ModalFocus, ScrollbarMetrics,
    TextAlign, TextEngine, TextInput, TextStyle, UiRect,
};

use crate::backend::{
    Category, InstallTarget, InstalledProfilePkg, NixOsConfigMode, NixSystemInfo, PackageEntry,
};
use crate::firmware::FirmwareStatus;
use crate::updates::UpdateCheckReport;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreTab {
    Discover,
    Search,
    Installed,
    System,
}

impl StoreTab {
    pub const ALL: &'static [StoreTab] = &[
        StoreTab::Discover,
        StoreTab::Search,
        StoreTab::Installed,
        StoreTab::System,
    ];

    pub fn i18n_key(self) -> &'static str {
        match self {
            StoreTab::Discover => "store.tab.discover",
            StoreTab::Search => "store.tab.search",
            StoreTab::Installed => "store.tab.installed",
            StoreTab::System => "store.tab.system",
        }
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreHit {
    SelectTab(StoreTab),
    SelectCategory(Category),
    SearchInput,
    SearchClear,
    RunSearch,
    Refresh,
    SelectRow(usize),
    InstallPkg(InstallTarget),
    RemovePkg,
    RunOncePkg,
    CopySnippet,
    CopyLogs,
    SystemUpdateSwitch,
    SystemUpdateBoot,
    SystemRollback,
    CheckUpdates,
    UpgradeAll,
    GarbageCollect,
    FirmwareRefresh,
    /// Index into the firmware update list.
    FirmwareInstall(usize),
    DismissStatus,
    ModalConfirm,
    ModalCancel,
}

impl StoreHit {
    /// Whether it is a button of the System tab, which Tab walks through.
    fn is_system_button(&self) -> bool {
        matches!(
            self,
            Self::CheckUpdates
                | Self::SystemUpdateSwitch
                | Self::SystemUpdateBoot
                | Self::SystemRollback
                | Self::UpgradeAll
                | Self::GarbageCollect
                | Self::FirmwareRefresh
                | Self::FirmwareInstall(_)
                | Self::CopyLogs
        )
    }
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

pub struct RenderView<'a> {
    pub theme: &'a Theme,
    pub tab: StoreTab,
    pub category: Category,
    pub packages: &'a [PackageEntry],
    pub installed: &'a [InstalledProfilePkg],
    pub selected: Option<usize>,
    pub scroll_row: usize,
    pub hovered: Option<&'a StoreHit>,
    /// The button of the System tab with the keyboard.
    pub focused: Option<&'a StoreHit>,
    pub sys_info: &'a NixSystemInfo,
    pub update_report: Option<&'a UpdateCheckReport>,
    pub firmware: &'a FirmwareStatus,
    pub busy_label: Option<&'a str>,
    pub busy_elapsed_secs: f32,
    pub logs: &'a [String],
    pub log_scroll: Option<usize>,
    pub status_msg: &'a str,
    pub status_is_err: bool,
    pub last_search_fallback: bool,
    pub list_sb_hovered: bool,
    pub list_sb_dragging: bool,
    pub log_sb_hovered: bool,
    pub log_sb_dragging: bool,
    pub modal: Option<ModalInfo<'a>>,
}

pub struct StoreRenderer {
    pub hit_zones: Vec<(HitRect, StoreHit)>,
    pub visible_rows: usize,
    pub visible_log_lines: usize,
    /// Distance between two packages and two log lines, in pixels.
    pub row_step: f32,
    pub log_line_step: f32,
    pub render_scale: f32,
    pub list_scrollbar: Option<ScrollbarMetrics>,
    pub log_scrollbar: Option<ScrollbarMetrics>,
    pub log_box_rect: Option<HitRect>,
    /// Physical `(x, y, w, h)` of the footer busy spinner, for spinner-only partial damage.
    pub spinner_rect: Option<(i32, i32, i32, i32)>,
}

impl StoreRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            visible_rows: 10,
            visible_log_lines: 6,
            row_step: 124.0,
            log_line_step: 34.0,
            render_scale: 2.0,
            list_scrollbar: None,
            log_scrollbar: None,
            log_box_rect: None,
            spinner_rect: None,
        }
    }

    pub fn hit_test(&self, px: f64, py: f64) -> Option<StoreHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in self.hit_zones.iter().rev() {
            if rect.contains(px * s, py * s) {
                return Some(hit.clone());
            }
        }
        None
    }

    /// The buttons of the System tab that were drawn and can be pressed, in reading order.
    pub fn system_buttons(&self) -> Vec<StoreHit> {
        let hits = self.hit_zones.iter().map(|(_, hit)| hit);
        hits.filter(|h| h.is_system_button()).cloned().collect()
    }

    pub fn is_over_log_box(&self, px: f64, py: f64) -> bool {
        let s = self.render_scale as f64;
        self.log_box_rect
            .is_some_and(|r| r.contains(px * s, py * s))
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        search_input: &mut TextInput,
        view: &RenderView<'_>,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.list_scrollbar = None;
        self.log_scrollbar = None;
        self.log_box_rect = None;
        self.spinner_rect = None;
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = vexel_ui::ui_layout_scale(buf_scale);

        let is_light = view.theme.meta.appearance == Appearance::Light;
        let bg = Color::from_hex_or(&view.theme.colors.bg, Color::rgba(15, 17, 23, 255));
        let sidebar_bg =
            Color::from_hex_or(&view.theme.colors.titlebar, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&view.theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&view.theme.colors.border, Color::rgba(46, 52, 68, 255));
        let accent = Color::from_hex_or(&view.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&view.theme.colors.accent_text, Color::WHITE);
        let ok_col = Color::from_hex_or(&view.theme.colors.ok, Color::rgba(72, 199, 142, 255));
        let err_col = Color::from_hex_or(&view.theme.colors.err, Color::rgba(229, 91, 105, 255));
        let text_pri = Color::from_hex_or(&view.theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &view.theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(
            &view.theme.colors.text_muted,
            Color::rgba(96, 105, 125, 255),
        );
        let hover_bg = if is_light {
            Color::rgba(15, 23, 42, 16)
        } else {
            Color::rgba(255, 255, 255, 16)
        };

        let ui_font = view.theme.typography.ui_font.clone();
        let mono_font = view.theme.typography.mono_font.clone();
        let base_sz = (view.theme.typography.base_size * s).clamp(11.0, 34.0);
        let title_sz = (base_sz * 1.18).clamp(13.0, 40.0);
        let sub_sz = (base_sz * 0.86).clamp(10.0, 30.0);
        let tiny_sz = (base_sz * 0.78).clamp(9.0, 26.0);
        let rad = (6.0 * s).clamp(4.0, 10.0);
        let px = |value: f32| (value * s).round() as i32;
        let short = h < px(500.);
        let narrow = w < px(740.);
        let pad = px(if short || narrow { 10. } else { 14. });

        canvas.clear(bg);

        // -----------------------------------------------------------------
        // 1. Left Sidebar
        // -----------------------------------------------------------------
        let side_w = px(if narrow { 156. } else { 196. }).min(w / 3);
        canvas.fill_rect(0.0, 0.0, side_w as f32, h as f32, sidebar_bg);
        canvas.fill_rect(side_w as f32 - 1.0, 0.0, 1.0, h as f32, border);

        let mut sy = pad;
        let app_title = vexel_i18n::t("store.header_title");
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
        sy += (23.0 * s).round() as i32;
        if short {
            sy += px(6.);
        } else {
            let app_sub = vexel_i18n::t("store.header_subtitle");
            text.draw_text(
                canvas,
                &app_sub,
                pad,
                sy,
                side_w - pad * 2,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            sy += (26.0 * s).round() as i32;
        }

        // Navigation Tabs
        let tab_h = px(if short { 26. } else { 32. });
        let tab_gap = px(if short { 2. } else { 4. });
        for &tab in StoreTab::ALL {
            let rect = HitRect {
                x: (10.0 * s).round() as i32,
                y: sy,
                w: side_w - (20.0 * s).round() as i32,
                h: tab_h,
            };
            let hit = StoreHit::SelectTab(tab);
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
            let mut lbl = vexel_i18n::t(tab.i18n_key());
            if tab == StoreTab::Installed && view.sys_info.profile_pkg_count > 0 {
                lbl = format!("{lbl} ({})", view.sys_info.profile_pkg_count);
            }
            let badge_count = match (tab, view.update_report) {
                (StoreTab::System, Some(rep)) if !rep.system_updates.is_empty() => {
                    rep.system_updates.len()
                }
                (StoreTab::Installed, Some(rep)) if !rep.profile_updates.is_empty() => {
                    rep.profile_updates.len()
                }
                _ => 0,
            };
            let badge_reserve = if badge_count > 0 {
                (28.0 * s).round() as i32
            } else {
                0
            };
            text.draw_text_ellipsized(
                canvas,
                &lbl,
                rect.x + (12.0 * s).round() as i32,
                rect.y,
                (rect.w - (18.0 * s).round() as i32 - badge_reserve).max(40),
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
            if badge_count > 0 {
                let bw = (22.0 * s).round() as i32;
                let bh = (18.0 * s).round() as i32;
                let bx = rect.x + rect.w - bw - (6.0 * s).round() as i32;
                let by = rect.y + (rect.h - bh) / 2;
                canvas.fill_rounded_rect(
                    bx as f32,
                    by as f32,
                    bw as f32,
                    bh as f32,
                    (bh as f32) * 0.5,
                    accent,
                );
                let b_txt = badge_count.to_string();
                text.draw_text(
                    canvas,
                    &b_txt,
                    bx,
                    by,
                    bw,
                    bh,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: tiny_sz * 0.92,
                        bold: true,
                        color: accent_txt,
                        align: TextAlign::Center,
                    },
                );
            }
            self.hit_zones.push((rect, hit));
            sy += tab_h + tab_gap;
        }

        let badge_h = px(44.);
        let badge_y = h - badge_h - px(10.);
        // All categories must stay above the status badge at minimum window height.
        if view.tab == StoreTab::Discover {
            sy += (10.0 * s).round() as i32;
            canvas.fill_rect(
                pad as f32,
                sy as f32,
                (side_w - pad * 2) as f32,
                1.0,
                border,
            );
            sy += (10.0 * s).round() as i32;
            let cat_hdr = vexel_i18n::t("store.categories_title");
            text.draw_text(
                canvas,
                &cat_hdr,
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

            let cat_gap = px(if short { 2. } else { 3. });
            let slot_h = (badge_y - sy - px(6.)) / Category::ALL.len() as i32;
            let cat_h = (slot_h - cat_gap).clamp(px(16.), px(27.));
            for &cat in Category::ALL {
                let rect = HitRect {
                    x: (10.0 * s).round() as i32,
                    y: sy,
                    w: side_w - (20.0 * s).round() as i32,
                    h: cat_h,
                };
                let hit = StoreHit::SelectCategory(cat);
                let active = view.category == cat;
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
                let lbl = vexel_i18n::t(cat.i18n_key());
                text.draw_text(
                    canvas,
                    &lbl,
                    rect.x + (10.0 * s).round() as i32,
                    rect.y,
                    rect.w - (16.0 * s).round() as i32,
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
                sy += cat_h + cat_gap;
            }
        }

        // Bottom Nix status badge in sidebar
        let badge_rect = HitRect {
            x: (10.0 * s).round() as i32,
            y: badge_y,
            w: side_w - (20.0 * s).round() as i32,
            h: badge_h,
        };
        canvas.fill_rounded_rect(
            badge_rect.x as f32,
            badge_rect.y as f32,
            badge_rect.w as f32,
            badge_rect.h as f32,
            rad,
            surface,
        );
        canvas.stroke_rounded_rect(
            badge_rect.x as f32,
            badge_rect.y as f32,
            badge_rect.w as f32,
            badge_rect.h as f32,
            rad,
            1.0,
            border,
        );
        let nix_dot_col = if view.sys_info.nix_available {
            ok_col
        } else {
            err_col
        };
        let dot_d = (7.0 * s).round();
        canvas.fill_rounded_rect(
            (badge_rect.x + (10.0 * s) as i32) as f32,
            (badge_rect.y + (11.0 * s) as i32) as f32,
            dot_d,
            dot_d,
            dot_d * 0.5,
            nix_dot_col,
        );
        let nix_lbl = if view.sys_info.nix_available {
            if view.sys_info.is_nixos {
                "NixOS · Flakes"
            } else {
                "Nix · Flakes"
            }
        } else {
            "Nix offline"
        };
        text.draw_text(
            canvas,
            nix_lbl,
            badge_rect.x + (22.0 * s).round() as i32,
            badge_rect.y + (5.0 * s).round() as i32,
            badge_rect.w - (28.0 * s).round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: tiny_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        let ver_short = if view.sys_info.nix_version.is_empty() {
            vexel_i18n::t("store.sys.no_nix_short")
        } else {
            view.sys_info.nix_version.clone()
        };
        text.draw_text(
            canvas,
            &ver_short,
            badge_rect.x + (10.0 * s).round() as i32,
            badge_rect.y + (22.0 * s).round() as i32,
            badge_rect.w - (18.0 * s).round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (tiny_sz * 0.90).max(8.5),
                bold: false,
                color: text_mut,
                align: TextAlign::Left,
            },
        );

        // -----------------------------------------------------------------
        // 2. Top Search & Action Bar
        // -----------------------------------------------------------------
        let main_x = side_w;
        let main_w = (w - side_w).max(200);
        let top_h = px(if short { 44. } else { 56. });
        let footer_h = px(if short { 28. } else { 32. });

        canvas.fill_rect(main_x as f32, 0.0, main_w as f32, top_h as f32, sidebar_bg);
        canvas.fill_rect(
            main_x as f32,
            top_h as f32 - 1.0,
            main_w as f32,
            1.0,
            border,
        );

        let btn_h = (32.0 * s).round() as i32;
        let top_y = (top_h - btn_h) / 2;
        let refresh_w = (96.0 * s).round() as i32;
        let search_btn_w = (86.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;

        let refresh_rect = HitRect {
            x: w - pad - refresh_w,
            y: top_y,
            w: refresh_w,
            h: btn_h,
        };
        let search_btn_rect = HitRect {
            x: refresh_rect.x - gap - search_btn_w,
            y: top_y,
            w: search_btn_w,
            h: btn_h,
        };
        let search_in_rect = HitRect {
            x: main_x + pad,
            y: top_y,
            w: (search_btn_rect.x - gap - (main_x + pad)).max(120),
            h: btn_h,
        };

        // Search input (shared TextInput widget with caret, selection, and clear button)
        let placeholder = vexel_i18n::t("store.search_placeholder");
        let input_res = search_input.render(
            canvas,
            text,
            search_in_rect.x as f32,
            search_in_rect.y as f32,
            search_in_rect.w as f32,
            search_in_rect.h as f32,
            s,
            view.theme,
            &placeholder,
            sub_sz,
            None,
        );
        self.hit_zones.push((search_in_rect, StoreHit::SearchInput));
        if let Some(clear_r) = input_res.action_rect {
            self.hit_zones
                .push((ui_to_hit(clear_r), StoreHit::SearchClear));
        }

        // Search submit button
        let s_hov = view.hovered == Some(&StoreHit::RunSearch);
        canvas.fill_rounded_rect(
            search_btn_rect.x as f32,
            search_btn_rect.y as f32,
            search_btn_rect.w as f32,
            search_btn_rect.h as f32,
            rad,
            if s_hov {
                accent.with_alpha(230)
            } else {
                accent
            },
        );
        let search_btn_lbl = vexel_i18n::t("store.btn.search");
        text.draw_text(
            canvas,
            &search_btn_lbl,
            search_btn_rect.x,
            search_btn_rect.y,
            search_btn_rect.w,
            search_btn_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: accent_txt,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((search_btn_rect, StoreHit::RunSearch));

        // Refresh button
        let can_refresh = view.busy_label.is_none();
        let r_hov = can_refresh && view.hovered == Some(&StoreHit::Refresh);
        canvas.fill_rounded_rect(
            refresh_rect.x as f32,
            refresh_rect.y as f32,
            refresh_rect.w as f32,
            refresh_rect.h as f32,
            rad,
            if r_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            refresh_rect.x as f32,
            refresh_rect.y as f32,
            refresh_rect.w as f32,
            refresh_rect.h as f32,
            rad,
            1.0,
            border,
        );
        let refresh_lbl = vexel_i18n::t("store.btn.refresh");
        text.draw_text(
            canvas,
            &refresh_lbl,
            refresh_rect.x,
            refresh_rect.y,
            refresh_rect.w,
            refresh_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: sub_sz,
                bold: false,
                color: if can_refresh { text_pri } else { text_mut },
                align: TextAlign::Center,
            },
        );
        if can_refresh {
            self.hit_zones.push((refresh_rect, StoreHit::Refresh));
        }

        // -----------------------------------------------------------------
        // 3. Main Content Area
        // -----------------------------------------------------------------
        let body_y = top_h;
        let body_h = (h - top_h - footer_h).max(120);

        if view.tab == StoreTab::System {
            self.render_system_tab(
                canvas, text, view, main_x, body_y, main_w, body_h, s, rad, pad, surface,
                sidebar_bg, border, accent, accent_txt, ok_col, err_col, hover_bg, text_pri,
                text_sec, text_mut, &ui_font, &mono_font, title_sz, sub_sz, tiny_sz,
            );
        } else {
            let detail_w = ((310.0 * s).round() as i32).min(main_w * 42 / 100);
            let list_w = (main_w - detail_w).max(200);

            // List Pane
            let row_h = (56.0 * s).round() as i32;
            let list_pad = (10.0 * s).round() as i32;
            let row_gap = (6.0 * s).round() as i32;
            let list_inner_h = (body_h - list_pad * 2).max(row_h);
            let vis = ((list_inner_h + row_gap) / (row_h + row_gap)).max(1) as usize;
            self.visible_rows = vis;
            self.row_step = (row_h + row_gap) as f32;

            let sb_w = (6.0 * s).max(4.0);
            let list_sb = ScrollbarMetrics::compute(
                (main_x + list_w) as f32 - sb_w - (4.0 * s),
                (body_y + list_pad) as f32,
                sb_w,
                list_inner_h as f32,
                view.packages.len(),
                vis,
                view.scroll_row,
                (28.0 * s).max(20.0),
            );
            let card_right_pad = if list_sb.is_some() {
                list_pad + (10.0 * s).round() as i32
            } else {
                list_pad
            };

            if view.packages.is_empty() {
                let empty_msg = match view.tab {
                    StoreTab::Search => vexel_i18n::t("store.empty.search"),
                    StoreTab::Installed => vexel_i18n::t("store.empty.installed"),
                    _ => vexel_i18n::t("store.empty.discover"),
                };
                text.draw_text(
                    canvas,
                    &empty_msg,
                    main_x + pad,
                    body_y + body_h / 3,
                    list_w - pad * 2,
                    (40.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: base_sz,
                        bold: false,
                        color: text_mut,
                        align: TextAlign::Center,
                    },
                );
            } else {
                let start = view.scroll_row.min(view.packages.len().saturating_sub(1));
                let end = (start + vis).min(view.packages.len());
                for (slot, idx) in (start..end).enumerate() {
                    let pkg = &view.packages[idx];
                    let ry = body_y + list_pad + (slot as i32) * (row_h + row_gap);
                    let rect = HitRect {
                        x: main_x + list_pad,
                        y: ry,
                        w: (list_w - list_pad - card_right_pad).max(120),
                        h: row_h,
                    };
                    let hit = StoreHit::SelectRow(idx);
                    let is_sel = view.selected == Some(idx);
                    let is_hov = view.hovered == Some(&hit);

                    let row_bg = if is_sel {
                        accent.with_alpha(38)
                    } else if is_hov {
                        hover_bg
                    } else {
                        surface
                    };
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        rad,
                        row_bg,
                    );
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        rad,
                        1.0,
                        if is_sel { accent } else { border },
                    );

                    // Installed pill on right of card
                    let mut right_reserve = (12.0 * s).round() as i32;
                    if pkg.is_installed() {
                        let pill_lbl = if pkg.profile_element.is_some() {
                            vexel_i18n::t("store.badge.installed")
                        } else {
                            vexel_i18n::t("store.badge.system")
                        };
                        let pill_w = (76.0 * s).round() as i32;
                        let pill_h = (20.0 * s).round() as i32;
                        let px = rect.x + rect.w - pill_w - (10.0 * s).round() as i32;
                        let py = rect.y + (9.0 * s).round() as i32;
                        let pill_col = if pkg.profile_element.is_some() {
                            ok_col
                        } else {
                            accent
                        };
                        canvas.fill_rounded_rect(
                            px as f32,
                            py as f32,
                            pill_w as f32,
                            pill_h as f32,
                            (4.0 * s).clamp(3.0, 6.0),
                            pill_col.with_alpha(38),
                        );
                        text.draw_text(
                            canvas,
                            &pill_lbl,
                            px,
                            py,
                            pill_w,
                            pill_h,
                            TextStyle {
                                font_family: Some(&mono_font),
                                monospace: true,
                                size: tiny_sz,
                                bold: true,
                                color: pill_col,
                                align: TextAlign::Center,
                            },
                        );
                        right_reserve = pill_w + (20.0 * s).round() as i32;
                    }

                    // Title + attr (avoid gluing the placeholder `"nixpkgs"` version onto the name)
                    let title_line = if pkg.name.eq_ignore_ascii_case(&pkg.attr) {
                        if pkg.version.is_empty() || pkg.version.eq_ignore_ascii_case("nixpkgs") {
                            pkg.name.clone()
                        } else {
                            format!("{}  {}", pkg.name, pkg.version)
                        }
                    } else {
                        format!("{}  ({})", pkg.name, pkg.attr)
                    };
                    text.draw_text_ellipsized(
                        canvas,
                        &title_line,
                        rect.x + (12.0 * s).round() as i32,
                        rect.y + (7.0 * s).round() as i32,
                        (rect.w - right_reserve - (14.0 * s).round() as i32).max(60),
                        (22.0 * s).round() as i32,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: base_sz * 0.96,
                            bold: true,
                            color: text_pri,
                            align: TextAlign::Left,
                        },
                    );
                    text.draw_text_ellipsized(
                        canvas,
                        &pkg.description,
                        rect.x + (12.0 * s).round() as i32,
                        rect.y + (29.0 * s).round() as i32,
                        (rect.w - (24.0 * s).round() as i32).max(60),
                        (20.0 * s).round() as i32,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: sub_sz * 0.94,
                            bold: false,
                            color: text_sec,
                            align: TextAlign::Left,
                        },
                    );

                    self.hit_zones.push((rect, hit));
                }
            }
            if let Some(sb) = list_sb {
                sb.render(
                    canvas,
                    view.list_sb_hovered,
                    view.list_sb_dragging,
                    view.theme,
                );
                self.list_scrollbar = Some(sb);
            }

            // Vertical divider before Detail Pane
            let det_x = main_x + list_w;
            canvas.fill_rect(det_x as f32, body_y as f32, 1.0, body_h as f32, border);
            canvas.fill_rect(
                (det_x + 1) as f32,
                body_y as f32,
                (detail_w - 1) as f32,
                body_h as f32,
                sidebar_bg,
            );

            // Right Detail Pane
            let dx = det_x + pad;
            let dw = (detail_w - pad * 2).max(120);
            let mut dy = body_y + pad;

            if let Some(pkg) = view.selected.and_then(|i| view.packages.get(i)) {
                text.draw_text_ellipsized(
                    canvas,
                    &pkg.name,
                    dx,
                    dy,
                    dw,
                    (28.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: title_sz,
                        bold: true,
                        color: text_pri,
                        align: TextAlign::Left,
                    },
                );
                dy += (28.0 * s).round() as i32;

                let meta_line = if pkg.version.is_empty() {
                    pkg.flake_ref()
                } else {
                    format!("{}  ·  {}", pkg.flake_ref(), pkg.version)
                };
                text.draw_text_ellipsized(
                    canvas,
                    &meta_line,
                    dx,
                    dy,
                    dw,
                    (20.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: tiny_sz,
                        bold: false,
                        color: accent,
                        align: TextAlign::Left,
                    },
                );
                dy += (26.0 * s).round() as i32;

                // Description card (multi-line word-wrapped with dynamic height)
                let desc_txt = if pkg.description.is_empty() {
                    vexel_i18n::t("store.detail.no_description")
                } else {
                    pkg.description.clone()
                };
                let desc_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                };
                let desc_pad_x = (10.0 * s).round() as i32;
                let desc_pad_y = (9.0 * s).round() as i32;
                let desc_inner_w = (dw - desc_pad_x * 2).max(40);
                let measured_h =
                    text.measure_wrapped_height(&desc_txt, desc_inner_w, 1.32, desc_style);
                let min_desc_h = (52.0 * s).round() as i32;
                // Keep both action buttons above the footer even for long descriptions.
                let max_desc_h = px(156.)
                    .min((body_h / 3).max(px(84.)))
                    .min(body_y + body_h - dy - px(168.));
                let desc_h =
                    (measured_h + desc_pad_y * 2).clamp(min_desc_h, max_desc_h.max(min_desc_h));
                canvas.fill_rounded_rect(
                    dx as f32,
                    dy as f32,
                    dw as f32,
                    desc_h as f32,
                    rad,
                    surface,
                );
                canvas.stroke_rounded_rect(
                    dx as f32,
                    dy as f32,
                    dw as f32,
                    desc_h as f32,
                    rad,
                    1.0,
                    border,
                );
                text.draw_text_wrapped(
                    canvas,
                    &desc_txt,
                    dx + desc_pad_x,
                    dy + desc_pad_y,
                    desc_inner_w,
                    (desc_h - desc_pad_y * 2).max(16),
                    1.32,
                    desc_style,
                );
                dy += desc_h + (12.0 * s).round() as i32;

                // Declarative Nix snippet card (`pkgs.<attr>`)
                let snip_lbl = vexel_i18n::t(if dw < px(200.) {
                    "store.detail.declarative_short"
                } else {
                    "store.detail.declarative_label"
                });
                text.draw_text_ellipsized(
                    canvas,
                    &snip_lbl,
                    dx,
                    dy,
                    dw,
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
                dy += (20.0 * s).round() as i32;

                let snip_h = (32.0 * s).round() as i32;
                let snip_rect = HitRect {
                    x: dx,
                    y: dy,
                    w: dw,
                    h: snip_h,
                };
                let snip_hov = view.hovered == Some(&StoreHit::CopySnippet);
                canvas.fill_rounded_rect(
                    snip_rect.x as f32,
                    snip_rect.y as f32,
                    snip_rect.w as f32,
                    snip_rect.h as f32,
                    rad,
                    if snip_hov { hover_bg } else { bg },
                );
                canvas.stroke_rounded_rect(
                    snip_rect.x as f32,
                    snip_rect.y as f32,
                    snip_rect.w as f32,
                    snip_rect.h as f32,
                    rad,
                    1.0,
                    if snip_hov { accent } else { border },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &pkg.nix_snippet(),
                    snip_rect.x + (10.0 * s).round() as i32,
                    snip_rect.y,
                    snip_rect.w - (70.0 * s).round() as i32,
                    snip_rect.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: sub_sz,
                        bold: false,
                        color: text_pri,
                        align: TextAlign::Left,
                    },
                );
                let copy_lbl = vexel_i18n::t("store.btn.copy");
                text.draw_text(
                    canvas,
                    &copy_lbl,
                    snip_rect.x + snip_rect.w - (62.0 * s).round() as i32,
                    snip_rect.y,
                    (54.0 * s).round() as i32,
                    snip_rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: tiny_sz,
                        bold: true,
                        color: accent,
                        align: TextAlign::Right,
                    },
                );
                self.hit_zones.push((snip_rect, StoreHit::CopySnippet));
                dy += snip_h + (14.0 * s).round() as i32;

                // Action Buttons: Primary (Install / Remove) + Try Now (`nix run`)
                let act_h = (36.0 * s).round() as i32;
                let busy = view.busy_label.is_some();

                if pkg.profile_element.is_some() {
                    let rem_rect = HitRect {
                        x: dx,
                        y: dy,
                        w: dw,
                        h: act_h,
                    };
                    let hov = !busy && view.hovered == Some(&StoreHit::RemovePkg);
                    canvas.fill_rounded_rect(
                        rem_rect.x as f32,
                        rem_rect.y as f32,
                        rem_rect.w as f32,
                        rem_rect.h as f32,
                        rad,
                        if busy {
                            surface
                        } else if hov {
                            err_col
                        } else {
                            err_col.with_alpha(210)
                        },
                    );
                    let lbl = vexel_i18n::t(
                        if pkg
                            .installed_entry(view.installed)
                            .is_some_and(InstalledProfilePkg::managed)
                        {
                            "store.btn.remove_managed"
                        } else {
                            "store.btn.remove"
                        },
                    );
                    text.draw_text(
                        canvas,
                        &lbl,
                        rem_rect.x,
                        rem_rect.y,
                        rem_rect.w,
                        rem_rect.h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: base_sz * 0.94,
                            bold: true,
                            color: if busy { text_mut } else { Color::WHITE },
                            align: TextAlign::Center,
                        },
                    );
                    if !busy {
                        self.hit_zones.push((rem_rect, StoreHit::RemovePkg));
                    }
                } else {
                    let inst_rect = HitRect {
                        x: dx,
                        y: dy,
                        w: dw,
                        h: act_h,
                    };
                    let target = view.sys_info.install_target;
                    let hov = !busy && view.hovered == Some(&StoreHit::InstallPkg(target));
                    canvas.fill_rounded_rect(
                        inst_rect.x as f32,
                        inst_rect.y as f32,
                        inst_rect.w as f32,
                        inst_rect.h as f32,
                        rad,
                        if busy {
                            surface
                        } else if hov {
                            accent.with_alpha(230)
                        } else {
                            accent
                        },
                    );
                    let lbl = target.button();
                    text.draw_text(
                        canvas,
                        &lbl,
                        inst_rect.x,
                        inst_rect.y,
                        inst_rect.w,
                        inst_rect.h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: base_sz * 0.94,
                            bold: true,
                            color: if busy { text_mut } else { accent_txt },
                            align: TextAlign::Center,
                        },
                    );
                    if !busy {
                        self.hit_zones
                            .push((inst_rect, StoreHit::InstallPkg(target)));
                    }
                }
                dy += act_h + (8.0 * s).round() as i32;

                // Secondary: `nix run` (try without installing!)
                let run_rect = HitRect {
                    x: dx,
                    y: dy,
                    w: dw,
                    h: (32.0 * s).round() as i32,
                };
                let r_hov = !busy && view.hovered == Some(&StoreHit::RunOncePkg);
                canvas.fill_rounded_rect(
                    run_rect.x as f32,
                    run_rect.y as f32,
                    run_rect.w as f32,
                    run_rect.h as f32,
                    rad,
                    if r_hov { hover_bg } else { surface },
                );
                canvas.stroke_rounded_rect(
                    run_rect.x as f32,
                    run_rect.y as f32,
                    run_rect.w as f32,
                    run_rect.h as f32,
                    rad,
                    1.0,
                    border,
                );
                let run_lbl = vexel_i18n::t("store.btn.try_run");
                text.draw_text(
                    canvas,
                    &run_lbl,
                    run_rect.x,
                    run_rect.y,
                    run_rect.w,
                    run_rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: sub_sz,
                        bold: true,
                        color: if busy { text_mut } else { text_pri },
                        align: TextAlign::Center,
                    },
                );
                if !busy {
                    self.hit_zones.push((run_rect, StoreHit::RunOncePkg));
                }
                dy += run_rect.h + (14.0 * s).round() as i32;
            } else {
                let hint = vexel_i18n::t("store.detail.select_hint");
                let hint_y = if view.logs.is_empty() {
                    body_y + body_h / 3
                } else {
                    dy
                };
                text.draw_text(
                    canvas,
                    &hint,
                    dx,
                    hint_y,
                    dw,
                    (40.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: sub_sz,
                        bold: false,
                        color: text_mut,
                        align: TextAlign::Center,
                    },
                );
                dy = hint_y + (48.0 * s).round() as i32;
            }

            // Live Nix log output box (scrollable + copyable if logs exist, even with no package selected)
            let rem_h = (body_y + body_h - pad - dy).max(0);
            if !view.logs.is_empty() && rem_h >= (64.0 * s) as i32 {
                let hdr_h = (20.0 * s).round() as i32;
                let copy_w = (58.0 * s).round() as i32;
                let log_hdr = vexel_i18n::t("store.detail.log_title");
                text.draw_text(
                    canvas,
                    &log_hdr,
                    dx,
                    dy,
                    (dw - copy_w - (6.0 * s).round() as i32).max(40),
                    hdr_h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: tiny_sz,
                        bold: true,
                        color: text_mut,
                        align: TextAlign::Left,
                    },
                );
                let copy_rect = HitRect {
                    x: dx + dw - copy_w,
                    y: dy,
                    w: copy_w,
                    h: hdr_h,
                };
                let copy_hov = view.hovered == Some(&StoreHit::CopyLogs);
                canvas.fill_rounded_rect(
                    copy_rect.x as f32,
                    copy_rect.y as f32,
                    copy_rect.w as f32,
                    copy_rect.h as f32,
                    (4.0 * s).clamp(3.0, 6.0),
                    if copy_hov { hover_bg } else { surface },
                );
                canvas.stroke_rounded_rect(
                    copy_rect.x as f32,
                    copy_rect.y as f32,
                    copy_rect.w as f32,
                    copy_rect.h as f32,
                    (4.0 * s).clamp(3.0, 6.0),
                    1.0,
                    if copy_hov { accent } else { border },
                );
                let copy_lbl = vexel_i18n::t("store.btn.copy");
                text.draw_text(
                    canvas,
                    &copy_lbl,
                    copy_rect.x,
                    copy_rect.y,
                    copy_rect.w,
                    copy_rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (tiny_sz * 0.92).max(8.5),
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((copy_rect, StoreHit::CopyLogs));

                dy += hdr_h + (4.0 * s).round() as i32;
                let box_h = (body_y + body_h - pad - dy).max(40);
                let box_rect = HitRect {
                    x: dx,
                    y: dy,
                    w: dw,
                    h: box_h,
                };
                self.log_box_rect = Some(box_rect);
                canvas.fill_rounded_rect(dx as f32, dy as f32, dw as f32, box_h as f32, rad, bg);
                canvas.stroke_rounded_rect(
                    dx as f32,
                    dy as f32,
                    dw as f32,
                    box_h as f32,
                    rad,
                    1.0,
                    border,
                );

                let line_h = (16.0 * s).round() as i32;
                let max_lines = ((box_h - (10.0 * s) as i32) / line_h).max(1) as usize;
                self.visible_log_lines = max_lines;
                self.log_line_step = line_h as f32;
                let max_off = view.logs.len().saturating_sub(max_lines);
                let start_l = view.log_scroll.map(|o| o.min(max_off)).unwrap_or(max_off);
                let end_l = (start_l + max_lines).min(view.logs.len());

                let sb_w = (5.0 * s).max(3.5);
                let log_sb = ScrollbarMetrics::compute(
                    (dx + dw) as f32 - sb_w - (4.0 * s),
                    (dy + (4.0 * s).round() as i32) as f32,
                    sb_w,
                    (box_h - (8.0 * s).round() as i32).max(16) as f32,
                    view.logs.len(),
                    max_lines,
                    start_l,
                    (20.0 * s).max(14.0),
                );
                let text_right_pad = if log_sb.is_some() {
                    (18.0 * s).round() as i32
                } else {
                    (16.0 * s).round() as i32
                };
                for (i, line) in view.logs[start_l..end_l].iter().enumerate() {
                    text.draw_text(
                        canvas,
                        line,
                        dx + (8.0 * s).round() as i32,
                        dy + (5.0 * s).round() as i32 + (i as i32) * line_h,
                        (dw - text_right_pad).max(30),
                        line_h,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (tiny_sz * 0.90).max(8.5),
                            bold: false,
                            color: text_sec,
                            align: TextAlign::Left,
                        },
                    );
                }
                if let Some(sb) = log_sb {
                    sb.render(
                        canvas,
                        view.log_sb_hovered,
                        view.log_sb_dragging,
                        view.theme,
                    );
                    self.log_scrollbar = Some(sb);
                }
            }
        }

        // -----------------------------------------------------------------
        // 4. Footer Status Bar (with spinner when busy & persistent dismissible error banner)
        // -----------------------------------------------------------------
        let foot_y = h - footer_h;
        let show_err_banner =
            view.busy_label.is_none() && !view.status_msg.is_empty() && view.status_is_err;
        canvas.fill_rect(
            main_x as f32,
            foot_y as f32,
            main_w as f32,
            footer_h as f32,
            if show_err_banner {
                err_col.with_alpha(36)
            } else {
                sidebar_bg
            },
        );
        canvas.fill_rect(
            main_x as f32,
            foot_y as f32,
            main_w as f32,
            1.0,
            if show_err_banner {
                err_col.with_alpha(150)
            } else {
                border
            },
        );

        let mut text_x = main_x + pad;
        let mut right_res = pad;

        if view.busy_label.is_some() {
            let sp_r = (6.0 * s).max(4.5);
            let cx = text_x as f32 + sp_r;
            let cy = foot_y as f32 + footer_h as f32 * 0.5;
            let ext = (sp_r + 2.0 * s + 2.0).ceil() as i32;
            self.spinner_rect = Some((
                cx.round() as i32 - ext,
                cy.round() as i32 - ext,
                ext * 2,
                ext * 2,
            ));
            draw_spinner(
                canvas,
                cx,
                cy,
                sp_r,
                (2.0 * s).max(1.5),
                view.busy_elapsed_secs,
                accent,
            );
            text_x += (sp_r * 2.0 + 8.0 * s).round() as i32;
        }

        if show_err_banner {
            let dis_w = (24.0 * s).round() as i32;
            let dis_h = (22.0 * s).round() as i32;
            let dis_rect = HitRect {
                x: w - pad - dis_w,
                y: foot_y + (footer_h - dis_h) / 2,
                w: dis_w,
                h: dis_h,
            };
            let dis_hov = view.hovered == Some(&StoreHit::DismissStatus);
            canvas.fill_rounded_rect(
                dis_rect.x as f32,
                dis_rect.y as f32,
                dis_rect.w as f32,
                dis_rect.h as f32,
                (4.0 * s).clamp(3.0, 6.0),
                if dis_hov {
                    err_col.with_alpha(120)
                } else {
                    err_col.with_alpha(55)
                },
            );
            text.draw_text(
                canvas,
                "×",
                dis_rect.x,
                dis_rect.y,
                dis_rect.w,
                dis_rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: sub_sz,
                    bold: true,
                    color: err_col,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((dis_rect, StoreHit::DismissStatus));
            right_res += dis_w + (8.0 * s).round() as i32;
        }

        let (foot_txt, foot_col) = if let Some(busy) = view.busy_label {
            let last_log = view
                .logs
                .last()
                .map(|l| format!("  ·  {l}"))
                .unwrap_or_default();
            (format!("{busy}{last_log}"), accent)
        } else if !view.status_msg.is_empty() {
            (
                view.status_msg.to_string(),
                if view.status_is_err { err_col } else { ok_col },
            )
        } else if view.tab == StoreTab::System {
            (vexel_i18n::t("store.sys.footer_hint"), text_mut)
        } else if view.last_search_fallback && view.tab == StoreTab::Search {
            (vexel_i18n::t("store.status.search_fallback"), text_sec)
        } else {
            (
                vexel_i18n::tf(
                    if narrow {
                        "store.footer_short"
                    } else {
                        "store.footer_hint"
                    },
                    &[("count", &view.packages.len().to_string())],
                ),
                text_mut,
            )
        };
        text.draw_text_ellipsized(
            canvas,
            &foot_txt,
            text_x,
            foot_y,
            (w - right_res - text_x).max(60),
            footer_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: tiny_sz,
                bold: view.busy_label.is_some() || show_err_banner,
                color: foot_col,
                align: TextAlign::Left,
            },
        );

        if view.tab == StoreTab::System {
            let mut zones = self.hit_zones.iter();
            if let Some((r, _)) = zones.find(|(_, hit)| view.focused == Some(hit)) {
                let rect = UiRect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
                draw_focus_ring(canvas, rect, s, view.theme);
            }
        }

        // -----------------------------------------------------------------
        // 5. Confirmation Modal Overlay (if open)
        // -----------------------------------------------------------------
        if let Some(modal) = &view.modal {
            self.hit_zones.clear();
            self.list_scrollbar = None;
            self.log_scrollbar = None;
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
                view.hovered == Some(&StoreHit::ModalConfirm),
                view.hovered == Some(&StoreHit::ModalCancel),
            );
            modal.focus.draw(canvas, confirm_r, cancel_r, s, view.theme);
            self.hit_zones
                .push((ui_to_hit(cancel_r), StoreHit::ModalCancel));
            self.hit_zones
                .push((ui_to_hit(confirm_r), StoreHit::ModalConfirm));
        }
    }

    /// Firmware panel of the System tab; returns its height.
    #[allow(clippy::too_many_arguments)]
    fn render_firmware_panel(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        view: &RenderView<'_>,
        x: i32,
        y: i32,
        w: i32,
        max_h: i32,
        short: bool,
        s: f32,
        rad: f32,
        colors: [Color; 11],
        ui_font: &str,
        sub_sz: f32,
        tiny_sz: f32,
    ) -> i32 {
        const MAX_ROWS: usize = 3;
        let [surface, bg_inner, border, accent, accent_txt, ok_col, err_col, hover_bg, text_pri, text_sec, text_mut] =
            colors;
        let px = |v: f32| (v * s).round() as i32;
        let busy = view.busy_label.is_some();
        let updates = view.firmware.updates();
        let narrow = w < px(520.);
        let panel_pad = px(if short { 5. } else { 10. });
        let hdr_h = px(if short { 24. } else { 26. });
        let row_h = px(if short { 40. } else { 44. });
        let more_line_h = px(20.0);
        // At least one row, more as the window's height allows; the header already says how
        // many there are, so the "+N more" line only shows when there's room for it.
        let avail = max_h - panel_pad * 2 - hdr_h;
        let fit = (avail / row_h.max(1)).max(1) as usize;
        let shown = updates.len().min(MAX_ROWS).min(fit);
        let more = updates.len() - shown;
        let more_h = if more > 0 && avail - shown as i32 * row_h >= more_line_h {
            more_line_h
        } else {
            0
        };
        let panel_h = panel_pad * 2 + hdr_h + shown as i32 * row_h + more_h;
        let has_updates = shown > 0;
        canvas.fill_rounded_rect(
            x as f32,
            y as f32,
            w as f32,
            panel_h as f32,
            rad,
            if has_updates {
                accent.with_alpha(20)
            } else {
                surface
            },
        );
        canvas.stroke_rounded_rect(
            x as f32,
            y as f32,
            w as f32,
            panel_h as f32,
            rad,
            1.0,
            if has_updates { accent } else { border },
        );

        let ix = x + panel_pad;
        let iw = w - panel_pad * 2;
        let hy = y + panel_pad;
        let style = |size: f32, bold: bool, color: Color, align: TextAlign| TextStyle {
            font_family: Some(ui_font),
            monospace: false,
            size,
            bold,
            color,
            align,
        };

        // Header: title, status, refresh button
        let title = vexel_i18n::t(if narrow {
            "store.fw.section_short"
        } else {
            "store.fw.section"
        });
        let title_w = px(if narrow { 72. } else { 150. }).min(iw / 3);
        text.draw_text(
            canvas,
            &title,
            ix,
            hy,
            title_w,
            hdr_h,
            style(sub_sz, true, text_pri, TextAlign::Left),
        );

        let can_refresh = !busy && !matches!(view.firmware, FirmwareStatus::Unavailable);
        let btn_w = px(if narrow { 108. } else { 170. });
        let btn_h = px(24.0);
        let ref_rect = HitRect {
            x: ix + iw - btn_w,
            y: hy + (hdr_h - btn_h) / 2,
            w: btn_w,
            h: btn_h,
        };
        if !matches!(view.firmware, FirmwareStatus::Unavailable) {
            let hov = can_refresh && view.hovered == Some(&StoreHit::FirmwareRefresh);
            canvas.fill_rounded_rect(
                ref_rect.x as f32,
                ref_rect.y as f32,
                ref_rect.w as f32,
                ref_rect.h as f32,
                rad,
                if hov { hover_bg } else { bg_inner },
            );
            canvas.stroke_rounded_rect(
                ref_rect.x as f32,
                ref_rect.y as f32,
                ref_rect.w as f32,
                ref_rect.h as f32,
                rad,
                1.0,
                if hov { accent } else { border },
            );
            text.draw_text(
                canvas,
                &vexel_i18n::t(if narrow {
                    "store.fw.refresh_short"
                } else {
                    "store.fw.btn_refresh"
                }),
                ref_rect.x,
                ref_rect.y,
                ref_rect.w,
                ref_rect.h,
                style(
                    tiny_sz,
                    true,
                    if can_refresh { text_pri } else { text_mut },
                    TextAlign::Center,
                ),
            );
            if can_refresh {
                self.hit_zones.push((ref_rect, StoreHit::FirmwareRefresh));
            }
        }

        let status = view.firmware.message();
        let status_col = match view.firmware {
            FirmwareStatus::Unknown => text_sec,
            FirmwareStatus::Unavailable => text_mut,
            FirmwareStatus::Error(_) => err_col,
            FirmwareStatus::Ready(list) if list.is_empty() => ok_col,
            FirmwareStatus::Ready(_) => accent,
        };
        let status_x = ix + title_w + px(8.0);
        let status_right = if matches!(view.firmware, FirmwareStatus::Unavailable) {
            ix + iw
        } else {
            ref_rect.x - px(8.0)
        };
        text.draw_text_ellipsized(
            canvas,
            &status,
            status_x,
            hy,
            (status_right - status_x).max(40),
            hdr_h,
            style(tiny_sz, has_updates, status_col, TextAlign::Left),
        );

        // One row per device: name, versions + summary, reboot hint, install button
        let mut ry = hy + hdr_h;
        for (idx, upd) in updates.iter().take(shown).enumerate() {
            canvas.fill_rect_fast(ix, ry, iw, 1, border);
            let inst_w = px(if narrow { 90. } else { 110. });
            let inst_h = px(26.0);
            let inst_rect = HitRect {
                x: ix + iw - inst_w,
                y: ry + (row_h - inst_h) / 2,
                w: inst_w,
                h: inst_h,
            };
            let hit = StoreHit::FirmwareInstall(idx);
            let hov = !busy && view.hovered == Some(&hit);
            canvas.fill_rounded_rect(
                inst_rect.x as f32,
                inst_rect.y as f32,
                inst_rect.w as f32,
                inst_rect.h as f32,
                rad,
                if busy {
                    bg_inner
                } else if hov {
                    accent.with_alpha(230)
                } else {
                    accent
                },
            );
            text.draw_text(
                canvas,
                &vexel_i18n::t("store.fw.btn_install"),
                inst_rect.x,
                inst_rect.y,
                inst_rect.w,
                inst_rect.h,
                style(
                    tiny_sz,
                    true,
                    if busy { text_mut } else { accent_txt },
                    TextAlign::Center,
                ),
            );
            if !busy {
                self.hit_zones.push((inst_rect, hit));
            }

            let mut text_right = inst_rect.x - px(10.0);
            if upd.needs_reboot {
                let badge_w = px(if narrow { 92. } else { 120. });
                text.draw_text_ellipsized(
                    canvas,
                    &vexel_i18n::t("store.fw.needs_reboot"),
                    text_right - badge_w,
                    ry,
                    badge_w,
                    row_h,
                    style(tiny_sz, false, text_sec, TextAlign::Right),
                );
                text_right -= badge_w + px(8.0);
            }
            let text_w = (text_right - ix).max(60);
            let name = if upd.vendor.is_empty() || upd.name.starts_with(&upd.vendor) {
                upd.name.clone()
            } else {
                format!("{} {}", upd.vendor, upd.name)
            };
            text.draw_text_ellipsized(
                canvas,
                &name,
                ix,
                ry + px(4.0),
                text_w,
                px(20.0),
                style(sub_sz * 0.94, true, text_pri, TextAlign::Left),
            );
            let mut detail = format!("{} → {}", upd.current_version, upd.new_version);
            if !upd.summary.is_empty() {
                detail.push_str(" · ");
                detail.push_str(&upd.summary);
            }
            text.draw_text_ellipsized(
                canvas,
                &detail,
                ix,
                ry + px(22.0),
                text_w,
                px(18.0),
                style(tiny_sz, false, text_sec, TextAlign::Left),
            );
            ry += row_h;
        }
        if more_h > 0 {
            text.draw_text_ellipsized(
                canvas,
                &vexel_i18n::tf("store.fw.more", &[("count", &more.to_string())]),
                ix,
                ry,
                iw,
                more_h,
                style(tiny_sz, false, text_mut, TextAlign::Left),
            );
        }
        panel_h
    }

    #[allow(clippy::too_many_arguments)]
    fn render_system_tab(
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
        bg_inner: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        ok_col: Color,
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
        let px = |value: f32| (value * s).round() as i32;
        // Reserve room for a firmware update and the log even at 680 × 440.
        let short = h < px(490.);
        let pad = if short { px(8.) } else { pad };
        let section_gap = px(if short { 5. } else { 10. });
        let mut y = y0 + pad;
        let inner_w = (w - pad * 2).max(240);
        let narrow = inner_w < px(535.);
        let gap = px(8.);

        // At minimum height the selected tab and the sidebar already show this.
        if h >= px(355.) {
            // Title + Nix version badge on the right
            let hdr = vexel_i18n::t("store.sys.title");
            let title_h = (26.0 * s).round() as i32;
            let nix_meta_w = (inner_w / 2).max(160);
            text.draw_text(
                canvas,
                &hdr,
                x0 + pad,
                y,
                (inner_w - nix_meta_w - gap).max(120),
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
            if !view.sys_info.nix_version.is_empty() {
                text.draw_text(
                    canvas,
                    &view.sys_info.nix_version,
                    x0 + pad + inner_w - nix_meta_w,
                    y,
                    nix_meta_w,
                    title_h,
                    TextStyle {
                        font_family: Some(mono_font),
                        monospace: true,
                        size: tiny_sz,
                        bold: false,
                        color: if view.sys_info.nix_available {
                            ok_col
                        } else {
                            text_mut
                        },
                        align: TextAlign::Right,
                    },
                );
            }
            y += title_h + (8.0 * s).round() as i32;
        }

        // 4 Compact Stat Cards (single 4-column row)
        let card4_w = (inner_w - gap * 3) / 4;
        let card_h = px(if short { 38. } else { 54. });
        let card_pad = px(if narrow { 6. } else { 10. });
        let gen_val = if view.sys_info.generation_count > 0 {
            format!(
                "{} ({})",
                view.sys_info.current_generation, view.sys_info.generation_count
            )
        } else {
            "—".to_string()
        };
        let os_val = if !view.sys_info.nixpkgs_ref.is_empty() {
            view.sys_info.nixpkgs_ref.clone()
        } else if !view.sys_info.os_pretty_name.is_empty() {
            view.sys_info.os_pretty_name.clone()
        } else if view.sys_info.is_nixos {
            "NixOS".to_string()
        } else {
            "—".to_string()
        };
        let cards: [(String, String, Color); 4] = [
            (
                vexel_i18n::t(if narrow {
                    "store.sys.card_system_short"
                } else {
                    "store.sys.card_system"
                }),
                os_val,
                if view.sys_info.is_nixos {
                    ok_col
                } else {
                    text_sec
                },
            ),
            (
                vexel_i18n::t(if narrow {
                    "store.sys.card_generations_short"
                } else {
                    "store.sys.card_generations"
                }),
                gen_val,
                text_pri,
            ),
            (
                vexel_i18n::t(if narrow {
                    "store.sys.card_profile_short"
                } else {
                    "store.sys.card_profile"
                }),
                view.sys_info.profile_pkg_count.to_string(),
                accent,
            ),
            (
                vexel_i18n::t(if narrow {
                    "store.sys.card_store_paths_short"
                } else {
                    "store.sys.card_store_paths"
                }),
                view.sys_info.store_path_count.to_string(),
                text_pri,
            ),
        ];

        for (i, (k, v, val_col)) in cards.into_iter().enumerate() {
            let cx = x0 + pad + (i as i32) * (card4_w + gap);
            let cw = if i == 3 {
                inner_w - 3 * (card4_w + gap)
            } else {
                card4_w
            };
            canvas.fill_rounded_rect(cx as f32, y as f32, cw as f32, card_h as f32, rad, surface);
            canvas.stroke_rounded_rect(
                cx as f32,
                y as f32,
                cw as f32,
                card_h as f32,
                rad,
                1.0,
                border,
            );
            text.draw_text(
                canvas,
                &k,
                cx + card_pad,
                y + px(if short { 2. } else { 7. }),
                cw - card_pad * 2,
                (16.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: true,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            text.draw_text_ellipsized(
                canvas,
                &v,
                cx + card_pad,
                y + px(if short { 17. } else { 24. }),
                cw - card_pad * 2,
                px(if short { 20. } else { 24. }),
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: sub_sz,
                    bold: true,
                    color: val_col,
                    align: TextAlign::Left,
                },
            );
        }
        y += card_h + section_gap;

        // Live Update Status Strip + "Check for Updates" button
        let busy = view.busy_label.is_some();
        let strip_h = px(if short { 34. } else { 40. });
        let strip_rect = HitRect {
            x: x0 + pad,
            y,
            w: inner_w,
            h: strip_h,
        };
        let has_pending = view.update_report.map(|r| r.has_updates()).unwrap_or(false);
        canvas.fill_rounded_rect(
            strip_rect.x as f32,
            strip_rect.y as f32,
            strip_rect.w as f32,
            strip_rect.h as f32,
            rad,
            if has_pending {
                accent.with_alpha(28)
            } else {
                surface
            },
        );
        canvas.stroke_rounded_rect(
            strip_rect.x as f32,
            strip_rect.y as f32,
            strip_rect.w as f32,
            strip_rect.h as f32,
            rad,
            1.0,
            if has_pending { accent } else { border },
        );
        let chk_btn_w = (156.0 * s).round() as i32;
        let chk_btn_h = (28.0 * s).round() as i32;
        let chk_rect = HitRect {
            x: strip_rect.x + strip_rect.w - chk_btn_w - (8.0 * s).round() as i32,
            y: strip_rect.y + (strip_rect.h - chk_btn_h) / 2,
            w: chk_btn_w,
            h: chk_btn_h,
        };
        let chk_hov = !busy && view.hovered == Some(&StoreHit::CheckUpdates);
        canvas.fill_rounded_rect(
            chk_rect.x as f32,
            chk_rect.y as f32,
            chk_rect.w as f32,
            chk_rect.h as f32,
            rad,
            if chk_hov { hover_bg } else { bg_inner },
        );
        canvas.stroke_rounded_rect(
            chk_rect.x as f32,
            chk_rect.y as f32,
            chk_rect.w as f32,
            chk_rect.h as f32,
            rad,
            1.0,
            if chk_hov { accent } else { border },
        );
        let chk_lbl = vexel_i18n::t("store.updates.btn_check");
        text.draw_text(
            canvas,
            &chk_lbl,
            chk_rect.x + (6.0 * s).round() as i32,
            chk_rect.y,
            chk_rect.w - (12.0 * s).round() as i32,
            chk_rect.h,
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
            self.hit_zones.push((chk_rect, StoreHit::CheckUpdates));
        }

        let (upd_text, upd_col) = match view.update_report {
            Some(rep) if rep.has_updates() => {
                let mut detail = vexel_i18n::tf(
                    "store.updates.found_summary",
                    &[
                        ("sys", &rep.system_updates.len().to_string()),
                        ("apps", &rep.profile_updates.len().to_string()),
                    ],
                );
                if !rep.system_updates.is_empty() {
                    let names: Vec<&str> = rep
                        .system_updates
                        .iter()
                        .take(3)
                        .map(|u| u.name.as_str())
                        .collect();
                    detail.push_str(&format!(" · {}", names.join(", ")));
                }
                if let Some(error) = &rep.error {
                    detail.push_str(&format!(" · {error}"));
                }
                (detail, accent)
            }
            Some(rep) if rep.error.is_some() => (rep.error.clone().unwrap_or_default(), err_col),
            Some(rep) if rep.checked_at_unix > 0 => {
                (vexel_i18n::t("store.updates.up_to_date"), ok_col)
            }
            _ => (vexel_i18n::t("store.updates.never_checked"), text_sec),
        };
        text.draw_text_ellipsized(
            canvas,
            &upd_text,
            strip_rect.x + (12.0 * s).round() as i32,
            strip_rect.y,
            (chk_rect.x - strip_rect.x - (20.0 * s).round() as i32).max(80),
            strip_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz * 0.94,
                bold: has_pending,
                color: upd_col,
                align: TextAlign::Left,
            },
        );

        y += strip_h + section_gap;

        // NixOS System Updates Panel (Flake / Channels / Live-ISO guard)
        let can_sys_update = !busy && view.sys_info.config_mode.can_update_system();
        let can_rollback = !busy && view.sys_info.can_rollback;

        let upd_panel_pad = px(if short { 5. } else { 12. });
        let btn_h = px(if short { 28. } else { 34. });
        let row1_h = px(if short { 18. } else { 22. });
        let button_gap = px(if short { 4. } else { 8. });
        let upd_panel_h = upd_panel_pad * 2 + row1_h + button_gap + btn_h;
        canvas.fill_rounded_rect(
            (x0 + pad) as f32,
            y as f32,
            inner_w as f32,
            upd_panel_h as f32,
            rad,
            surface,
        );
        canvas.stroke_rounded_rect(
            (x0 + pad) as f32,
            y as f32,
            inner_w as f32,
            upd_panel_h as f32,
            rad,
            1.0,
            border,
        );

        let panel_x = x0 + pad + upd_panel_pad;
        let panel_inner_w = (inner_w - upd_panel_pad * 2).max(160);
        let row1_y = y + upd_panel_pad;

        let sys_upd_title = vexel_i18n::t("store.sys.nixos_section");
        let title_w = (panel_inner_w * 38 / 100).max(150);
        text.draw_text(
            canvas,
            &sys_upd_title,
            panel_x,
            row1_y,
            title_w,
            row1_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );

        let (mode_badge, mode_col) = match view.sys_info.config_mode {
            NixOsConfigMode::Flake => {
                let mut detail = vexel_i18n::tf(
                    "store.sys.mode_flake",
                    &[("path", &view.sys_info.flake_dir)],
                );
                if !view.sys_info.flake_lock_date.is_empty() {
                    detail.push_str(&format!(" · {}", view.sys_info.flake_lock_date));
                }
                (detail, ok_col)
            }
            NixOsConfigMode::Channels => (vexel_i18n::t("store.sys.mode_channels"), ok_col),
            NixOsConfigMode::LiveIso => (vexel_i18n::t("store.sys.mode_live_iso"), text_sec),
            NixOsConfigMode::Unconfigured => {
                (vexel_i18n::t("store.sys.mode_unconfigured"), text_mut)
            }
            NixOsConfigMode::NotNixOs => (vexel_i18n::t("store.sys.mode_not_nixos"), text_mut),
        };
        text.draw_text_ellipsized(
            canvas,
            &mode_badge,
            panel_x + title_w + gap,
            row1_y,
            (panel_inner_w - title_w - gap).max(80),
            row1_h,
            TextStyle {
                font_family: Some(mono_font),
                monospace: true,
                size: tiny_sz,
                bold: false,
                color: mode_col,
                align: TextAlign::Right,
            },
        );

        let sys_btn_y = row1_y + row1_h + button_gap;
        let btn3_w = (panel_inner_w - gap * 2) / 3;
        let sw_rect = HitRect {
            x: panel_x,
            y: sys_btn_y,
            w: btn3_w,
            h: btn_h,
        };
        let boot_rect = HitRect {
            x: panel_x + btn3_w + gap,
            y: sys_btn_y,
            w: btn3_w,
            h: btn_h,
        };
        let rb_x = panel_x + (btn3_w + gap) * 2;
        let rb_rect = HitRect {
            x: rb_x,
            y: sys_btn_y,
            w: (panel_x + panel_inner_w - rb_x).max(60),
            h: btn_h,
        };

        // 1. Update System Now (nixos-rebuild switch)
        let sw_hov = can_sys_update && view.hovered == Some(&StoreHit::SystemUpdateSwitch);
        canvas.fill_rounded_rect(
            sw_rect.x as f32,
            sw_rect.y as f32,
            sw_rect.w as f32,
            sw_rect.h as f32,
            rad,
            if !can_sys_update {
                bg_inner
            } else if sw_hov {
                accent.with_alpha(230)
            } else {
                accent
            },
        );
        if !can_sys_update {
            canvas.stroke_rounded_rect(
                sw_rect.x as f32,
                sw_rect.y as f32,
                sw_rect.w as f32,
                sw_rect.h as f32,
                rad,
                1.0,
                border,
            );
        }
        let sw_lbl = vexel_i18n::t(if narrow {
            "store.sys.btn_sys_switch_short"
        } else {
            "store.sys.btn_sys_switch"
        });
        text.draw_text(
            canvas,
            &sw_lbl,
            sw_rect.x + (6.0 * s).round() as i32,
            sw_rect.y,
            sw_rect.w - (12.0 * s).round() as i32,
            sw_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: if can_sys_update { accent_txt } else { text_mut },
                align: TextAlign::Center,
            },
        );
        if can_sys_update {
            self.hit_zones.push((sw_rect, StoreHit::SystemUpdateSwitch));
        }

        // 2. Update on Next Reboot (nixos-rebuild boot)
        let boot_hov = can_sys_update && view.hovered == Some(&StoreHit::SystemUpdateBoot);
        canvas.fill_rounded_rect(
            boot_rect.x as f32,
            boot_rect.y as f32,
            boot_rect.w as f32,
            boot_rect.h as f32,
            rad,
            if boot_hov { hover_bg } else { bg_inner },
        );
        canvas.stroke_rounded_rect(
            boot_rect.x as f32,
            boot_rect.y as f32,
            boot_rect.w as f32,
            boot_rect.h as f32,
            rad,
            1.0,
            if boot_hov { accent } else { border },
        );
        let boot_lbl = vexel_i18n::t(if narrow {
            "store.sys.btn_sys_boot_short"
        } else {
            "store.sys.btn_sys_boot"
        });
        text.draw_text(
            canvas,
            &boot_lbl,
            boot_rect.x + (6.0 * s).round() as i32,
            boot_rect.y,
            boot_rect.w - (12.0 * s).round() as i32,
            boot_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: if can_sys_update { text_pri } else { text_mut },
                align: TextAlign::Center,
            },
        );
        if can_sys_update {
            self.hit_zones.push((boot_rect, StoreHit::SystemUpdateBoot));
        }

        // 3. Rollback Previous Generation
        let rb_hov = can_rollback && view.hovered == Some(&StoreHit::SystemRollback);
        canvas.fill_rounded_rect(
            rb_rect.x as f32,
            rb_rect.y as f32,
            rb_rect.w as f32,
            rb_rect.h as f32,
            rad,
            if rb_hov {
                err_col.with_alpha(38)
            } else {
                bg_inner
            },
        );
        canvas.stroke_rounded_rect(
            rb_rect.x as f32,
            rb_rect.y as f32,
            rb_rect.w as f32,
            rb_rect.h as f32,
            rad,
            1.0,
            if rb_hov { err_col } else { border },
        );
        let rb_lbl = vexel_i18n::t("store.sys.btn_sys_rollback");
        text.draw_text(
            canvas,
            &rb_lbl,
            rb_rect.x + (6.0 * s).round() as i32,
            rb_rect.y,
            rb_rect.w - (12.0 * s).round() as i32,
            rb_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: if can_rollback {
                    if rb_hov {
                        err_col
                    } else {
                        text_pri
                    }
                } else {
                    text_mut
                },
                align: TextAlign::Center,
            },
        );
        if can_rollback {
            self.hit_zones.push((rb_rect, StoreHit::SystemRollback));
        }

        y += upd_panel_h + section_gap;

        // Profile & Store Maintenance Actions
        let card_w = (inner_w - gap) / 2;
        let upg_rect = HitRect {
            x: x0 + pad,
            y,
            w: card_w,
            h: btn_h,
        };
        let gc_rect = HitRect {
            x: x0 + pad + card_w + gap,
            y,
            w: inner_w - card_w - gap,
            h: btn_h,
        };

        let upg_hov = !busy && view.hovered == Some(&StoreHit::UpgradeAll);
        canvas.fill_rounded_rect(
            upg_rect.x as f32,
            upg_rect.y as f32,
            upg_rect.w as f32,
            upg_rect.h as f32,
            rad,
            if upg_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            upg_rect.x as f32,
            upg_rect.y as f32,
            upg_rect.w as f32,
            upg_rect.h as f32,
            rad,
            1.0,
            if upg_hov { accent } else { border },
        );
        let upg_lbl = vexel_i18n::t("store.sys.btn_upgrade_all");
        text.draw_text(
            canvas,
            &upg_lbl,
            upg_rect.x,
            upg_rect.y,
            upg_rect.w,
            upg_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: if busy { text_mut } else { text_pri },
                align: TextAlign::Center,
            },
        );
        if !busy {
            self.hit_zones.push((upg_rect, StoreHit::UpgradeAll));
        }

        let gc_hov = !busy && view.hovered == Some(&StoreHit::GarbageCollect);
        canvas.fill_rounded_rect(
            gc_rect.x as f32,
            gc_rect.y as f32,
            gc_rect.w as f32,
            gc_rect.h as f32,
            rad,
            if gc_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(
            gc_rect.x as f32,
            gc_rect.y as f32,
            gc_rect.w as f32,
            gc_rect.h as f32,
            rad,
            1.0,
            if gc_hov { accent } else { border },
        );
        let gc_lbl = vexel_i18n::t("store.sys.btn_gc");
        text.draw_text(
            canvas,
            &gc_lbl,
            gc_rect.x,
            gc_rect.y,
            gc_rect.w,
            gc_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: sub_sz,
                bold: true,
                color: if busy { text_mut } else { text_pri },
                align: TextAlign::Center,
            },
        );
        if !busy {
            self.hit_zones.push((gc_rect, StoreHit::GarbageCollect));
        }
        let panel_gap = px(if short { 5. } else { 12. });
        y += btn_h + panel_gap;

        // Firmware updates (fwupd)
        // Keep output readable without reserving most of the panel for an empty log.
        let log_reserve = px(if short || view.logs.len() < 4 {
            75.
        } else {
            110.
        });
        let fw_max_h = y0 + h - pad - y - panel_gap - log_reserve;
        y += self.render_firmware_panel(
            canvas,
            text,
            view,
            x0 + pad,
            y,
            inner_w,
            fw_max_h,
            short,
            s,
            rad,
            [
                surface, bg_inner, border, accent, accent_txt, ok_col, err_col, hover_bg, text_pri,
                text_sec, text_mut,
            ],
            ui_font,
            sub_sz,
            tiny_sz,
        );
        y += panel_gap;

        // Nix Output Log Panel (scrollable + copyable)
        let hdr_h = (22.0 * s).round() as i32;
        let copy_w = (64.0 * s).round() as i32;
        let inline = y0 + h - pad - y < px(70.);
        if !inline {
            let log_hdr = vexel_i18n::t("store.detail.log_title");
            text.draw_text(
                canvas,
                &log_hdr,
                x0 + pad,
                y,
                (inner_w - copy_w - (8.0 * s).round() as i32).max(60),
                hdr_h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: true,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
        }
        if !view.logs.is_empty() {
            let copy_rect = HitRect {
                x: x0 + pad + inner_w - copy_w,
                y,
                w: copy_w,
                h: hdr_h,
            };
            let copy_hov = view.hovered == Some(&StoreHit::CopyLogs);
            canvas.fill_rounded_rect(
                copy_rect.x as f32,
                copy_rect.y as f32,
                copy_rect.w as f32,
                copy_rect.h as f32,
                (4.0 * s).clamp(3.0, 6.0),
                if copy_hov { hover_bg } else { surface },
            );
            canvas.stroke_rounded_rect(
                copy_rect.x as f32,
                copy_rect.y as f32,
                copy_rect.w as f32,
                copy_rect.h as f32,
                (4.0 * s).clamp(3.0, 6.0),
                1.0,
                if copy_hov { accent } else { border },
            );
            let copy_lbl = vexel_i18n::t("store.btn.copy");
            text.draw_text(
                canvas,
                &copy_lbl,
                copy_rect.x,
                copy_rect.y,
                copy_rect.w,
                copy_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: true,
                    color: accent,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((copy_rect, StoreHit::CopyLogs));
        }
        if !inline {
            y += hdr_h + px(4.);
        }
        let inner_w = if inline && !view.logs.is_empty() {
            inner_w - copy_w - gap
        } else {
            inner_w
        };
        let log_h = (y0 + h - pad - y).max(1);
        let log_box = HitRect {
            x: x0 + pad,
            y,
            w: inner_w,
            h: log_h,
        };
        self.log_box_rect = Some(log_box);
        canvas.fill_rounded_rect(
            (x0 + pad) as f32,
            y as f32,
            inner_w as f32,
            log_h as f32,
            rad,
            bg_inner,
        );
        canvas.stroke_rounded_rect(
            (x0 + pad) as f32,
            y as f32,
            inner_w as f32,
            log_h as f32,
            rad,
            1.0,
            border,
        );

        if view.logs.is_empty() {
            let tip = vexel_i18n::t("store.sys.log_empty");
            text.draw_text(
                canvas,
                &tip,
                x0 + pad + (12.0 * s).round() as i32,
                y + px(10.).min((log_h - px(22.)).max(0) / 2),
                inner_w - px(24.),
                px(22.),
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: tiny_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
        } else {
            let line_h = (17.0 * s).round() as i32;
            let max_lines = ((log_h - (12.0 * s) as i32) / line_h).max(1) as usize;
            self.visible_log_lines = max_lines;
            self.log_line_step = line_h as f32;
            let max_off = view.logs.len().saturating_sub(max_lines);
            let start_l = view.log_scroll.map(|o| o.min(max_off)).unwrap_or(max_off);
            let end_l = (start_l + max_lines).min(view.logs.len());

            let sb_w = (6.0 * s).max(4.0);
            let log_sb = ScrollbarMetrics::compute(
                (x0 + pad + inner_w) as f32 - sb_w - (5.0 * s),
                (y + (5.0 * s).round() as i32) as f32,
                sb_w,
                (log_h - (10.0 * s).round() as i32).max(16) as f32,
                view.logs.len(),
                max_lines,
                start_l,
                (22.0 * s).max(16.0),
            );
            let right_pad = if log_sb.is_some() {
                (24.0 * s).round() as i32
            } else {
                (20.0 * s).round() as i32
            };
            for (i, line) in view.logs[start_l..end_l].iter().enumerate() {
                text.draw_text(
                    canvas,
                    line,
                    x0 + pad + (10.0 * s).round() as i32,
                    y + (6.0 * s).round() as i32 + (i as i32) * line_h,
                    (inner_w - right_pad).max(40),
                    line_h,
                    TextStyle {
                        font_family: Some(mono_font),
                        monospace: true,
                        size: tiny_sz,
                        bold: false,
                        color: text_sec,
                        align: TextAlign::Left,
                    },
                );
            }
            if let Some(sb) = log_sb {
                sb.render(
                    canvas,
                    view.log_sb_hovered,
                    view.log_sb_dragging,
                    view.theme,
                );
                self.log_scrollbar = Some(sb);
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::FirmwareUpdate;

    fn test_view<'a>(
        theme: &'a Theme,
        sys_info: &'a NixSystemInfo,
        firmware: &'a FirmwareStatus,
    ) -> RenderView<'a> {
        RenderView {
            theme,
            tab: StoreTab::System,
            category: Category::All,
            packages: &[],
            installed: &[],
            selected: None,
            scroll_row: 0,
            hovered: None,
            focused: None,
            sys_info,
            update_report: None,
            firmware,
            busy_label: None,
            busy_elapsed_secs: 0.0,
            logs: &[],
            log_scroll: None,
            status_msg: "",
            status_is_err: false,
            last_search_fallback: false,
            list_sb_hovered: false,
            list_sb_dragging: false,
            log_sb_hovered: false,
            log_sb_dragging: false,
            modal: None,
        }
    }

    #[test]
    fn minimum_window_keeps_category_and_package_actions_above_the_footer() {
        vexel_i18n::init();
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml")).unwrap();
        let sys = NixSystemInfo {
            install_target: InstallTarget::ManagedSystem,
            ..Default::default()
        };
        let mut packages = crate::backend::curated_catalog();
        packages[0].description = "long description ".repeat(120);
        let view = RenderView {
            tab: StoreTab::Discover,
            selected: Some(0),
            packages: &packages,
            ..test_view(&theme, &sys, &FirmwareStatus::Unknown)
        };
        let mut text = TextEngine::new();
        let mut search = TextInput::new();
        let mut renderer = StoreRenderer::new();
        for scale in [1.0, 1.25, 2.0] {
            let mut canvas = Canvas::new((680. * scale) as u32, (440. * scale) as u32).unwrap();
            renderer.render(&mut canvas, &mut text, &mut search, &view, scale);
            let px = |value: f32| (value * vexel_ui::ui_layout_scale(scale)).round() as i32;
            let bottom = canvas.height() as i32;
            for expected in Category::ALL
                .iter()
                .copied()
                .map(StoreHit::SelectCategory)
                .chain([
                    StoreHit::InstallPkg(InstallTarget::ManagedSystem),
                    StoreHit::RunOncePkg,
                    StoreHit::CopySnippet,
                ])
            {
                let (r, _) = renderer
                    .hit_zones
                    .iter()
                    .find(|(_, hit)| *hit == expected)
                    .unwrap();
                let reserve = if matches!(expected, StoreHit::SelectCategory(_)) {
                    px(44.) + px(10.)
                } else {
                    px(28.)
                };
                assert!(r.y + r.h <= bottom - reserve, "{expected:?} {r:?}");
                assert_eq!(
                    renderer.hit_test(
                        f64::from(r.x + r.w / 2) / f64::from(scale),
                        f64::from(r.y + r.h / 2) / f64::from(scale)
                    ),
                    Some(expected)
                );
            }
        }
    }

    #[test]
    fn compact_system_page_keeps_firmware_and_log_actions_visible() {
        vexel_i18n::init();
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("load test theme");
        let sys_info = NixSystemInfo {
            is_nixos: true,
            config_mode: NixOsConfigMode::Flake,
            can_rollback: true,
            ..Default::default()
        };
        let firmware = FirmwareStatus::Ready(vec![
            FirmwareUpdate {
                device_id: "ssd".into(),
                name: "SSD".into(),
                vendor: String::new(),
                current_version: "1".into(),
                new_version: "2".into(),
                summary: String::new(),
                needs_reboot: true,
            };
            4
        ]);
        let logs = vec!["a log line".to_string(); 120];
        let view = RenderView {
            logs: &logs,
            ..test_view(&theme, &sys_info, &firmware)
        };
        let mut text = TextEngine::new();
        let mut search = TextInput::new();
        let mut renderer = StoreRenderer::new();
        for (height, scale) in [
            (440, 1.),
            (440, 1.25),
            (440, 2.),
            (480, 1.),
            (560, 1.),
            (580, 1.),
            (670, 1.),
        ] {
            let mut canvas =
                Canvas::new((680. * scale) as u32, (height as f32 * scale) as u32).unwrap();
            renderer.render(&mut canvas, &mut text, &mut search, &view, scale);
            let px = |value: f32| (value * vexel_ui::ui_layout_scale(scale)).round() as i32;
            let footer = if (canvas.height() as i32) < px(500.) {
                px(28.)
            } else {
                px(32.)
            };
            let bottom = canvas.height() as i32 - footer;
            let system = renderer.system_buttons();
            for expected in [
                StoreHit::FirmwareRefresh,
                StoreHit::FirmwareInstall(0),
                StoreHit::CopyLogs,
            ] {
                assert!(system.contains(&expected));
            }
            let log = renderer.log_box_rect.unwrap();
            assert!(
                log.h >= px(25.) && log.y + log.h <= bottom,
                "{height} {scale} {log:?}"
            );
            for (r, hit) in renderer
                .hit_zones
                .iter()
                .filter(|(_, hit)| hit.is_system_button())
            {
                assert!(r.y + r.h <= bottom, "{height} {scale} {hit:?} {r:?}");
                assert!(
                    r.y + r.h <= log.y || r.x >= log.x + log.w,
                    "{hit:?} {r:?} {log:?}"
                );
                assert_eq!(
                    renderer.hit_test(
                        f64::from(r.x + r.w / 2) / f64::from(scale),
                        f64::from(r.y + r.h / 2) / f64::from(scale)
                    ),
                    Some(hit.clone())
                );
            }
        }
    }

    #[test]
    fn tab_reaches_every_button_of_the_system_page() {
        vexel_i18n::init();
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("load test theme");
        let sys_info = NixSystemInfo {
            is_nixos: true,
            config_mode: NixOsConfigMode::Flake,
            can_rollback: true,
            ..Default::default()
        };
        let firmware = FirmwareStatus::Ready(vec![FirmwareUpdate {
            device_id: "ssd".into(),
            name: "SSD".into(),
            vendor: String::new(),
            current_version: "1".into(),
            new_version: "2".into(),
            summary: String::new(),
            needs_reboot: true,
        }]);
        let logs = ["done".to_string()];
        let (mut text, mut search) = (TextEngine::new(), TextInput::new());
        let mut canvas = Canvas::new(1020, 760).expect("alloc canvas");
        let mut renderer = StoreRenderer::new();
        let mut draw = |focused: Option<&StoreHit>, busy_label| {
            let view = RenderView {
                focused,
                busy_label,
                logs: &logs,
                ..test_view(&theme, &sys_info, &firmware)
            };
            renderer.render(&mut canvas, &mut text, &mut search, &view, 1.0);
            let zones = renderer.hit_zones.clone();
            (
                renderer.system_buttons(),
                canvas.as_rgba_bytes().to_vec(),
                zones,
            )
        };

        let (buttons, plain, zones) = draw(None, None);
        assert_eq!(
            buttons,
            [
                StoreHit::CheckUpdates,
                StoreHit::SystemUpdateSwitch,
                StoreHit::SystemUpdateBoot,
                StoreHit::SystemRollback,
                StoreHit::UpgradeAll,
                StoreHit::GarbageCollect,
                StoreHit::FirmwareRefresh,
                StoreHit::FirmwareInstall(0),
                StoreHit::CopyLogs,
            ]
        );
        // Nothing else can be clicked there: the rest is the sidebar and the search bar.
        let others = zones.iter().filter(|(_, hit)| !hit.is_system_button());
        for (_, hit) in others {
            assert!(
                matches!(
                    hit,
                    StoreHit::SelectTab(_)
                        | StoreHit::SearchInput
                        | StoreHit::RunSearch
                        | StoreHit::Refresh
                ),
                "{hit:?}"
            );
        }
        // Each of them shows that it has the keyboard, unless it is off.
        for button in &buttons {
            assert_ne!(draw(Some(button), None).1, plain, "{button:?}");
        }
        let (buttons, off, _) = draw(None, Some("…"));
        assert_eq!(buttons, [StoreHit::CopyLogs]);
        assert_eq!(draw(Some(&StoreHit::GarbageCollect), Some("…")).1, off);
    }
}
