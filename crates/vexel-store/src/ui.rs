use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::backend::{Category, NixSystemInfo, PackageEntry};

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
    RunSearch,
    Refresh,
    SelectRow(usize),
    InstallPkg,
    RemovePkg,
    RunOncePkg,
    CopySnippet,
    UpgradeAll,
    GarbageCollect,
}

pub struct RenderView<'a> {
    pub theme: &'a Theme,
    pub tab: StoreTab,
    pub category: Category,
    pub query: &'a str,
    pub search_focused: bool,
    pub packages: &'a [PackageEntry],
    pub selected: Option<usize>,
    pub scroll_row: usize,
    pub hovered: Option<&'a StoreHit>,
    pub sys_info: &'a NixSystemInfo,
    pub busy_label: Option<&'a str>,
    pub logs: &'a [String],
    pub status_msg: &'a str,
    pub status_is_err: bool,
    pub last_search_fallback: bool,
}

pub struct StoreRenderer {
    pub hit_zones: Vec<(HitRect, StoreHit)>,
    pub visible_rows: usize,
    pub render_scale: f32,
}

impl StoreRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            visible_rows: 10,
            render_scale: 2.0,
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

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        view: &RenderView<'_>,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = buf_scale.clamp(1.0, 3.0);

        let is_light = view.theme.meta.appearance == Appearance::Light;
        let bg = Color::from_hex_or(&view.theme.colors.bg, Color::rgba(15, 17, 23, 255));
        let sidebar_bg = Color::from_hex_or(&view.theme.colors.titlebar, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&view.theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&view.theme.colors.border, Color::rgba(46, 52, 68, 255));
        let accent = Color::from_hex_or(&view.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&view.theme.colors.accent_text, Color::WHITE);
        let ok_col = Color::from_hex_or(&view.theme.colors.ok, Color::rgba(72, 199, 142, 255));
        let err_col = Color::from_hex_or(&view.theme.colors.err, Color::rgba(229, 91, 105, 255));
        let text_pri = Color::from_hex_or(&view.theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(&view.theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
        let text_mut = Color::from_hex_or(&view.theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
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
        let pad = (14.0 * s).round() as i32;

        canvas.clear(bg);

        // -----------------------------------------------------------------
        // 1. Left Sidebar
        // -----------------------------------------------------------------
        let side_w = ((196.0 * s).round() as i32).min(w / 3);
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

        // Navigation Tabs
        let tab_h = (32.0 * s).round() as i32;
        let tab_gap = (4.0 * s).round() as i32;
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
                canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, rad, accent.with_alpha(46));
                canvas.fill_rect(rect.x as f32, (rect.y + (6.0 * s) as i32) as f32, (3.0 * s).max(2.0), (rect.h - (12.0 * s) as i32) as f32, accent);
            } else if hovered {
                canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, rad, hover_bg);
            }
            let mut lbl = vexel_i18n::t(tab.i18n_key());
            if tab == StoreTab::Installed && view.sys_info.profile_pkg_count > 0 {
                lbl = format!("{lbl} ({})", view.sys_info.profile_pkg_count);
            }
            text.draw_text(
                canvas,
                &lbl,
                rect.x + (12.0 * s).round() as i32,
                rect.y,
                rect.w - (18.0 * s).round() as i32,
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
            self.hit_zones.push((rect, hit));
            sy += tab_h + tab_gap;
        }

        // Category filter pills (Discover tab)
        if view.tab == StoreTab::Discover {
            sy += (10.0 * s).round() as i32;
            canvas.fill_rect(pad as f32, sy as f32, (side_w - pad * 2) as f32, 1.0, border);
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

            let cat_h = (27.0 * s).round() as i32;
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
                    canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, rad, surface);
                    canvas.stroke_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, rad, 1.0, accent);
                } else if hovered {
                    canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, rad, hover_bg);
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
                sy += cat_h + (3.0 * s).round() as i32;
            }
        }

        // Bottom Nix status badge in sidebar
        let badge_h = (44.0 * s).round() as i32;
        let badge_rect = HitRect {
            x: (10.0 * s).round() as i32,
            y: h - badge_h - (10.0 * s).round() as i32,
            w: side_w - (20.0 * s).round() as i32,
            h: badge_h,
        };
        canvas.fill_rounded_rect(badge_rect.x as f32, badge_rect.y as f32, badge_rect.w as f32, badge_rect.h as f32, rad, surface);
        canvas.stroke_rounded_rect(badge_rect.x as f32, badge_rect.y as f32, badge_rect.w as f32, badge_rect.h as f32, rad, 1.0, border);
        let nix_dot_col = if view.sys_info.nix_available { ok_col } else { err_col };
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
            if view.sys_info.is_nixos { "NixOS · Flakes" } else { "Nix · Flakes" }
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
        let top_h = (56.0 * s).round() as i32;
        let footer_h = (32.0 * s).round() as i32;

        canvas.fill_rect(main_x as f32, 0.0, main_w as f32, top_h as f32, sidebar_bg);
        canvas.fill_rect(main_x as f32, top_h as f32 - 1.0, main_w as f32, 1.0, border);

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

        // Search input
        canvas.fill_rounded_rect(search_in_rect.x as f32, search_in_rect.y as f32, search_in_rect.w as f32, search_in_rect.h as f32, rad, bg);
        canvas.stroke_rounded_rect(
            search_in_rect.x as f32,
            search_in_rect.y as f32,
            search_in_rect.w as f32,
            search_in_rect.h as f32,
            rad,
            if view.search_focused { (1.5 * s).max(1.5) } else { 1.0 },
            if view.search_focused { accent } else { border },
        );
        let (disp_q, q_col) = if view.query.is_empty() {
            (vexel_i18n::t("store.search_placeholder"), text_mut)
        } else if view.search_focused {
            (format!("{}|", view.query), text_pri)
        } else {
            (view.query.to_string(), text_pri)
        };
        text.draw_text(
            canvas,
            &disp_q,
            search_in_rect.x + (10.0 * s).round() as i32,
            search_in_rect.y,
            search_in_rect.w - (18.0 * s).round() as i32,
            search_in_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: sub_sz,
                bold: false,
                color: q_col,
                align: TextAlign::Left,
            },
        );
        self.hit_zones.push((search_in_rect, StoreHit::SearchInput));

        // Search submit button
        let s_hov = view.hovered == Some(&StoreHit::RunSearch);
        canvas.fill_rounded_rect(
            search_btn_rect.x as f32,
            search_btn_rect.y as f32,
            search_btn_rect.w as f32,
            search_btn_rect.h as f32,
            rad,
            if s_hov { accent.with_alpha(230) } else { accent },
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
        let r_hov = view.hovered == Some(&StoreHit::Refresh);
        canvas.fill_rounded_rect(
            refresh_rect.x as f32,
            refresh_rect.y as f32,
            refresh_rect.w as f32,
            refresh_rect.h as f32,
            rad,
            if r_hov { hover_bg } else { surface },
        );
        canvas.stroke_rounded_rect(refresh_rect.x as f32, refresh_rect.y as f32, refresh_rect.w as f32, refresh_rect.h as f32, rad, 1.0, border);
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
                color: text_pri,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((refresh_rect, StoreHit::Refresh));

        // -----------------------------------------------------------------
        // 3. Main Content Area
        // -----------------------------------------------------------------
        let body_y = top_h;
        let body_h = (h - top_h - footer_h).max(120);

        if view.tab == StoreTab::System {
            self.render_system_tab(
                canvas,
                text,
                view,
                main_x,
                body_y,
                main_w,
                body_h,
                s,
                rad,
                pad,
                surface,
                sidebar_bg,
                border,
                accent,
                accent_txt,
                ok_col,
                hover_bg,
                text_pri,
                text_sec,
                text_mut,
                &ui_font,
                &mono_font,
                base_sz,
                title_sz,
                sub_sz,
                tiny_sz,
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
                        w: list_w - list_pad * 2,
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
                    canvas.fill_rounded_rect(rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32, rad, row_bg);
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
                        let pill_col = if pkg.profile_element.is_some() { ok_col } else { accent };
                        canvas.fill_rounded_rect(px as f32, py as f32, pill_w as f32, pill_h as f32, (4.0 * s).clamp(3.0, 6.0), pill_col.with_alpha(38));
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

                    // Title + attr
                    let title_line = if pkg.name.eq_ignore_ascii_case(&pkg.attr) {
                        format!("{}  {}", pkg.name, pkg.version)
                    } else {
                        format!("{}  ({})", pkg.name, pkg.attr)
                    };
                    text.draw_text(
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
                    text.draw_text(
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

            // Vertical divider before Detail Pane
            let det_x = main_x + list_w;
            canvas.fill_rect(det_x as f32, body_y as f32, 1.0, body_h as f32, border);
            canvas.fill_rect((det_x + 1) as f32, body_y as f32, (detail_w - 1) as f32, body_h as f32, sidebar_bg);

            // Right Detail Pane
            let dx = det_x + pad;
            let dw = (detail_w - pad * 2).max(120);
            let mut dy = body_y + pad;

            if let Some(pkg) = view.selected.and_then(|i| view.packages.get(i)) {
                text.draw_text(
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
                text.draw_text(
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

                // Description card
                let desc_h = (64.0 * s).round() as i32;
                canvas.fill_rounded_rect(dx as f32, dy as f32, dw as f32, desc_h as f32, rad, surface);
                canvas.stroke_rounded_rect(dx as f32, dy as f32, dw as f32, desc_h as f32, rad, 1.0, border);
                let desc_txt = if pkg.description.is_empty() {
                    vexel_i18n::t("store.detail.no_description")
                } else {
                    pkg.description.clone()
                };
                text.draw_text(
                    canvas,
                    &desc_txt,
                    dx + (10.0 * s).round() as i32,
                    dy + (8.0 * s).round() as i32,
                    dw - (20.0 * s).round() as i32,
                    desc_h - (16.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: sub_sz,
                        bold: false,
                        color: text_sec,
                        align: TextAlign::Left,
                    },
                );
                dy += desc_h + (12.0 * s).round() as i32;

                // Declarative Nix snippet card (`pkgs.<attr>`)
                let snip_lbl = vexel_i18n::t("store.detail.declarative_label");
                text.draw_text(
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
                let snip_rect = HitRect { x: dx, y: dy, w: dw, h: snip_h };
                let snip_hov = view.hovered == Some(&StoreHit::CopySnippet);
                canvas.fill_rounded_rect(snip_rect.x as f32, snip_rect.y as f32, snip_rect.w as f32, snip_rect.h as f32, rad, if snip_hov { hover_bg } else { bg });
                canvas.stroke_rounded_rect(snip_rect.x as f32, snip_rect.y as f32, snip_rect.w as f32, snip_rect.h as f32, rad, 1.0, if snip_hov { accent } else { border });
                text.draw_text(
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
                    let rem_rect = HitRect { x: dx, y: dy, w: dw, h: act_h };
                    let hov = !busy && view.hovered == Some(&StoreHit::RemovePkg);
                    canvas.fill_rounded_rect(
                        rem_rect.x as f32,
                        rem_rect.y as f32,
                        rem_rect.w as f32,
                        rem_rect.h as f32,
                        rad,
                        if busy { surface } else if hov { err_col } else { err_col.with_alpha(210) },
                    );
                    let lbl = vexel_i18n::t("store.btn.remove");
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
                    let inst_rect = HitRect { x: dx, y: dy, w: dw, h: act_h };
                    let hov = !busy && view.hovered == Some(&StoreHit::InstallPkg);
                    canvas.fill_rounded_rect(
                        inst_rect.x as f32,
                        inst_rect.y as f32,
                        inst_rect.w as f32,
                        inst_rect.h as f32,
                        rad,
                        if busy { surface } else if hov { accent.with_alpha(230) } else { accent },
                    );
                    let lbl = vexel_i18n::t("store.btn.install");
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
                        self.hit_zones.push((inst_rect, StoreHit::InstallPkg));
                    }
                }
                dy += act_h + (8.0 * s).round() as i32;

                // Secondary: `nix run` (try without installing!)
                let run_rect = HitRect { x: dx, y: dy, w: dw, h: (32.0 * s).round() as i32 };
                let r_hov = !busy && view.hovered == Some(&StoreHit::RunOncePkg);
                canvas.fill_rounded_rect(
                    run_rect.x as f32,
                    run_rect.y as f32,
                    run_rect.w as f32,
                    run_rect.h as f32,
                    rad,
                    if r_hov { hover_bg } else { surface },
                );
                canvas.stroke_rounded_rect(run_rect.x as f32, run_rect.y as f32, run_rect.w as f32, run_rect.h as f32, rad, 1.0, border);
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

                // Live Nix log output box (if logs exist)
                let rem_h = (body_y + body_h - pad - dy).max(0);
                if !view.logs.is_empty() && rem_h >= (64.0 * s) as i32 {
                    let log_hdr = vexel_i18n::t("store.detail.log_title");
                    text.draw_text(
                        canvas,
                        &log_hdr,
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
                    let box_h = (body_y + body_h - pad - dy).max(40);
                    canvas.fill_rounded_rect(dx as f32, dy as f32, dw as f32, box_h as f32, rad, bg);
                    canvas.stroke_rounded_rect(dx as f32, dy as f32, dw as f32, box_h as f32, rad, 1.0, border);

                    let line_h = (16.0 * s).round() as i32;
                    let max_lines = ((box_h - (10.0 * s) as i32) / line_h).max(1) as usize;
                    let start_l = view.logs.len().saturating_sub(max_lines);
                    for (i, line) in view.logs[start_l..].iter().enumerate() {
                        text.draw_text(
                            canvas,
                            line,
                            dx + (8.0 * s).round() as i32,
                            dy + (5.0 * s).round() as i32 + (i as i32) * line_h,
                            dw - (16.0 * s).round() as i32,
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
                }
            } else {
                let hint = vexel_i18n::t("store.detail.select_hint");
                text.draw_text(
                    canvas,
                    &hint,
                    dx,
                    body_y + body_h / 3,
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
            }
        }

        // -----------------------------------------------------------------
        // 4. Footer Status Bar
        // -----------------------------------------------------------------
        let foot_y = h - footer_h;
        canvas.fill_rect(main_x as f32, foot_y as f32, main_w as f32, footer_h as f32, sidebar_bg);
        canvas.fill_rect(main_x as f32, foot_y as f32, main_w as f32, 1.0, border);

        let (foot_txt, foot_col) = if let Some(busy) = view.busy_label {
            let last_log = view.logs.last().map(|l| format!("  ·  {l}")).unwrap_or_default();
            (format!("● {busy}{last_log}"), accent)
        } else if !view.status_msg.is_empty() {
            (view.status_msg.to_string(), if view.status_is_err { err_col } else { ok_col })
        } else if view.last_search_fallback && view.tab == StoreTab::Search {
            (vexel_i18n::t("store.status.search_fallback"), text_sec)
        } else {
            (
                vexel_i18n::tf(
                    "store.footer_hint",
                    &[("count", &view.packages.len().to_string())],
                ),
                text_mut,
            )
        };
        text.draw_text(
            canvas,
            &foot_txt,
            main_x + pad,
            foot_y,
            main_w - pad * 2,
            footer_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: tiny_sz,
                bold: view.busy_label.is_some(),
                color: foot_col,
                align: TextAlign::Left,
            },
        );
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
        hover_bg: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        ui_font: &str,
        mono_font: &str,
        base_sz: f32,
        title_sz: f32,
        sub_sz: f32,
        tiny_sz: f32,
    ) {
        let mut y = y0 + pad;
        let inner_w = (w - pad * 2).max(200);
        let gap = (10.0 * s).round() as i32;

        let hdr = vexel_i18n::t("store.sys.title");
        text.draw_text(
            canvas,
            &hdr,
            x0 + pad,
            y,
            inner_w,
            (28.0 * s).round() as i32,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        y += (34.0 * s).round() as i32;

        // 4 Stat Cards (2x2)
        let card_w = (inner_w - gap) / 2;
        let card_h = (64.0 * s).round() as i32;
        let gen_val = if view.sys_info.generation_count > 0 {
            format!("{} ({})", view.sys_info.current_generation, view.sys_info.generation_count)
        } else {
            "—".to_string()
        };
        let cards: [(String, String, Color); 4] = [
            (
                vexel_i18n::t("store.sys.card_nix"),
                if view.sys_info.nix_version.is_empty() {
                    "—".to_string()
                } else {
                    view.sys_info.nix_version.clone()
                },
                if view.sys_info.nix_available { ok_col } else { text_sec },
            ),
            (
                vexel_i18n::t("store.sys.card_profile"),
                view.sys_info.profile_pkg_count.to_string(),
                accent,
            ),
            (
                vexel_i18n::t("store.sys.card_generations"),
                gen_val,
                text_pri,
            ),
            (
                vexel_i18n::t("store.sys.card_store_paths"),
                view.sys_info.store_path_count.to_string(),
                text_pri,
            ),
        ];

        for (i, (k, v, val_col)) in cards.into_iter().enumerate() {
            let col = (i % 2) as i32;
            let row = (i / 2) as i32;
            let cx = x0 + pad + col * (card_w + gap);
            let cy = y + row * (card_h + gap);
            canvas.fill_rounded_rect(cx as f32, cy as f32, card_w as f32, card_h as f32, rad, surface);
            canvas.stroke_rounded_rect(cx as f32, cy as f32, card_w as f32, card_h as f32, rad, 1.0, border);
            text.draw_text(
                canvas,
                &k,
                cx + (12.0 * s).round() as i32,
                cy + (8.0 * s).round() as i32,
                card_w - (24.0 * s).round() as i32,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: tiny_sz,
                    bold: true,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                &v,
                cx + (12.0 * s).round() as i32,
                cy + (28.0 * s).round() as i32,
                card_w - (24.0 * s).round() as i32,
                (26.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: base_sz * 1.05,
                    bold: true,
                    color: val_col,
                    align: TextAlign::Left,
                },
            );
        }
        y += card_h * 2 + gap * 2 + (6.0 * s).round() as i32;

        // Maintenance Actions
        let busy = view.busy_label.is_some();
        let btn_h = (38.0 * s).round() as i32;
        let upg_rect = HitRect { x: x0 + pad, y, w: card_w, h: btn_h };
        let gc_rect = HitRect { x: x0 + pad + card_w + gap, y, w: card_w, h: btn_h };

        let upg_hov = !busy && view.hovered == Some(&StoreHit::UpgradeAll);
        canvas.fill_rounded_rect(
            upg_rect.x as f32,
            upg_rect.y as f32,
            upg_rect.w as f32,
            upg_rect.h as f32,
            rad,
            if busy { surface } else if upg_hov { accent.with_alpha(230) } else { accent },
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
                color: if busy { text_mut } else { accent_txt },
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
        canvas.stroke_rounded_rect(gc_rect.x as f32, gc_rect.y as f32, gc_rect.w as f32, gc_rect.h as f32, rad, 1.0, border);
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
        y += btn_h + (16.0 * s).round() as i32;

        // Nix Output Log Panel
        let log_hdr = vexel_i18n::t("store.detail.log_title");
        text.draw_text(
            canvas,
            &log_hdr,
            x0 + pad,
            y,
            inner_w,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: tiny_sz,
                bold: true,
                color: text_mut,
                align: TextAlign::Left,
            },
        );
        y += (22.0 * s).round() as i32;

        let log_h = (y0 + h - pad - y).max(60);
        canvas.fill_rounded_rect((x0 + pad) as f32, y as f32, inner_w as f32, log_h as f32, rad, bg_inner);
        canvas.stroke_rounded_rect((x0 + pad) as f32, y as f32, inner_w as f32, log_h as f32, rad, 1.0, border);

        if view.logs.is_empty() {
            let tip = vexel_i18n::t("store.sys.log_empty");
            text.draw_text(
                canvas,
                &tip,
                x0 + pad + (12.0 * s).round() as i32,
                y + (10.0 * s).round() as i32,
                inner_w - (24.0 * s).round() as i32,
                (22.0 * s).round() as i32,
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
            let start_l = view.logs.len().saturating_sub(max_lines);
            for (i, line) in view.logs[start_l..].iter().enumerate() {
                text.draw_text(
                    canvas,
                    line,
                    x0 + pad + (10.0 * s).round() as i32,
                    y + (6.0 * s).round() as i32 + (i as i32) * line_h,
                    inner_w - (20.0 * s).round() as i32,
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
        }
    }
}
