use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::loader::DecodedImage;

pub const TOOLBAR_H_LOGICAL: i32 = 38;
pub const STATUSBAR_H_LOGICAL: i32 = 26;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewHit {
    Prev,
    Next,
    RotateLeft,
    RotateRight,
    FlipH,
    FlipV,
    ToggleCrop,
    ToggleInfo,
    ToggleSlideshow,
    Fit,
    Zoom100,
    ResetEdits,
    Save,
    SaveCopy,
}

pub struct ViewRenderer {
    pub hit_zones: Vec<(Rect, ViewHit)>,
    pub hovered: Option<ViewHit>,
    pub render_scale: f32,
    pub viewport_phys: Rect,
}

impl ViewRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            hovered: None,
            render_scale: 2.0,
            viewport_phys: Rect { x: 0, y: 76, w: 1600, h: 900 },
        }
    }

    pub fn hit_test(&self, logical_x: f64, logical_y: f64) -> Option<ViewHit> {
        let s = self.render_scale as f64;
        for (r, h) in &self.hit_zones {
            if r.contains(logical_x * s, logical_y * s) {
                return Some(*h);
            }
        }
        None
    }

    pub fn viewport_rect_for(w_phys: i32, h_phys: i32, buf_scale: f32) -> Rect {
        let tb_h = (TOOLBAR_H_LOGICAL as f32 * buf_scale).round() as i32;
        let sb_h = (STATUSBAR_H_LOGICAL as f32 * buf_scale).round() as i32;
        Rect {
            x: 0,
            y: tb_h,
            w: w_phys.max(1),
            h: (h_phys - tb_h - sb_h).max(1),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        current_img: Option<&DecodedImage>,
        error_msg: Option<&str>,
        loading: bool,
        index: usize,
        total: usize,
        modified: bool,
        zoom: f64,
        pan_x: f64,
        pan_y: f64,
        crop_mode: bool,
        crop_rect: Option<(f64, f64, f64, f64)>,
        show_info: bool,
        exif_tags: &[(String, String)],
        slideshow: bool,
        status_msg: &str,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = buf_scale.clamp(1.0, 3.0);

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(16, 18, 24, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let bar_bg = Color::from_hex_or(&theme.colors.taskbar, Color::rgba(17, 19, 25, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let warn_col = Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255));
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));

        let is_light = theme.meta.appearance == Appearance::Light;
        let hover_bg = if is_light {
            Color::rgba(15, 23, 42, 16)
        } else {
            Color::rgba(255, 255, 255, 18)
        };
        let checker_a = if is_light {
            Color::rgba(226, 230, 238, 255)
        } else {
            Color::rgba(36, 40, 52, 255)
        };
        let checker_b = if is_light {
            Color::rgba(244, 246, 250, 255)
        } else {
            Color::rgba(26, 30, 40, 255)
        };

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let ui_sz = (theme.typography.base_size * s * 0.92).clamp(11.0, 36.0);
        let small_sz = (theme.typography.base_size * s * 0.80).clamp(10.0, 30.0);
        let mono_sz = (theme.typography.mono_size * s * 0.84).clamp(10.0, 30.0);
        let r_sm = (4.0 * s).clamp(3.0, 8.0);
        let line_t = (1.0 * s).round().max(1.0) as i32;

        // Viewport background (slightly deeper than chrome for photo contrast)
        let vp_bg = if is_light { bg } else { Color::rgba(13, 15, 21, 255) };
        canvas.clear(vp_bg);

        let tb_h = (TOOLBAR_H_LOGICAL as f32 * s).round() as i32;
        let sb_h = (STATUSBAR_H_LOGICAL as f32 * s).round() as i32;
        let vp = Self::viewport_rect_for(w, h, s);
        self.viewport_phys = vp;

        // =====================================================================
        // 1. IMAGE VIEWPORT
        // =====================================================================
        if let Some(img) = current_img {
            canvas.blit_rgba_viewport(
                &img.rgba,
                img.width,
                img.height,
                vp.x,
                vp.y,
                vp.w,
                vp.h,
                vp.x as f64 + pan_x,
                vp.y as f64 + pan_y,
                zoom,
                checker_a,
                checker_b,
            );

            // Interactive Crop Selection Overlay (in image coords -> screen coords)
            if crop_mode {
                if let Some((ix0, iy0, ix1, iy1)) = crop_rect {
                    let sx0 = (vp.x as f64 + pan_x + ix0.min(ix1) * zoom).round() as f32;
                    let sy0 = (vp.y as f64 + pan_y + iy0.min(iy1) * zoom).round() as f32;
                    let sx1 = (vp.x as f64 + pan_x + ix0.max(ix1) * zoom).round() as f32;
                    let sy1 = (vp.y as f64 + pan_y + iy0.max(iy1) * zoom).round() as f32;
                    let cw = (sx1 - sx0).max(2.0);
                    let ch = (sy1 - sy0).max(2.0);
                    canvas.fill_rect(sx0, sy0, cw, ch, accent.with_alpha(36));
                    canvas.stroke_rounded_rect(sx0, sy0, cw, ch, 2.0, (2.0 * s).max(2.0), accent);

                    let rw_px = (ix1 - ix0).abs().round() as u32;
                    let rh_px = (iy1 - iy0).abs().round() as u32;
                    let dim_lbl = format!("{rw_px} × {rh_px} px  (Enter = Zuschneiden)");
                    let pill_w = (230.0 * s).min(vp.w as f32 - 20.0);
                    let pill_h = 24.0 * s;
                    let px = sx0.clamp(vp.x as f32 + 8.0, (vp.x + vp.w) as f32 - pill_w - 8.0);
                    let py = (sy0 - pill_h - 6.0 * s).max(vp.y as f32 + 8.0);
                    canvas.fill_rounded_rect(px, py, pill_w, pill_h, r_sm, bar_bg.with_alpha(232));
                    canvas.stroke_rounded_rect(px, py, pill_w, pill_h, r_sm, 1.0, accent);
                    text.draw_text(
                        canvas,
                        &dim_lbl,
                        px as i32,
                        py as i32,
                        pill_w as i32,
                        pill_h as i32,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_sz * 0.90).max(9.5),
                            bold: true,
                            color: text_pri,
                            align: TextAlign::Center,
                        },
                    );
                } else {
                    let hint = vexel_i18n::t("view.crop_hint");
                    let bw = (480.0 * s).min(vp.w as f32 - 24.0);
                    let bh = 28.0 * s;
                    let bx = vp.x as f32 + (vp.w as f32 - bw) * 0.5;
                    let by = vp.y as f32 + 12.0 * s;
                    canvas.fill_rounded_rect(bx, by, bw, bh, r_sm, bar_bg.with_alpha(228));
                    canvas.stroke_rounded_rect(bx, by, bw, bh, r_sm, 1.0, accent);
                    text.draw_text(
                        canvas,
                        &hint,
                        bx as i32,
                        by as i32,
                        bw as i32,
                        bh as i32,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: (small_sz * 0.95).max(10.0),
                            bold: true,
                            color: accent,
                            align: TextAlign::Center,
                        },
                    );
                }
            }

            // Info / EXIF Metadata HUD Card (top-left of viewport)
            if show_info {
                let mut rows: Vec<(String, String)> = vec![
                    (
                        vexel_i18n::t("view.info_file"),
                        img.path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                    (
                        vexel_i18n::t("view.info_resolution"),
                        format!(
                            "{} × {} px ({:.2} MP)",
                            img.width,
                            img.height,
                            (img.width as f64 * img.height as f64) / 1_000_000.0
                        ),
                    ),
                    (
                        vexel_i18n::t("view.info_aspect"),
                        format!("{:.2}:1", img.width as f64 / img.height.max(1) as f64),
                    ),
                    (
                        vexel_i18n::t("view.info_format_size"),
                        format!("{}  ·  {}", img.format_label, format_bytes(img.file_size)),
                    ),
                ];
                for (k, v) in exif_tags.iter().take(6) {
                    rows.push((k.clone(), v.clone()));
                }
                let card_w = (320.0 * s).min(vp.w as f32 - 24.0);
                let row_h = 20.0 * s;
                let card_h = 34.0 * s + rows.len() as f32 * row_h + 10.0 * s;
                let cx = vp.x as f32 + 12.0 * s;
                let cy = vp.y as f32 + 12.0 * s;
                canvas.fill_rounded_rect(cx, cy, card_w, card_h, 7.0 * s, bar_bg.with_alpha(232));
                canvas.stroke_rounded_rect(cx, cy, card_w, card_h, 7.0 * s, 1.0, border);
                let info_title = vexel_i18n::t("view.info_title");
                text.draw_text(
                    canvas,
                    &info_title,
                    (cx + 12.0 * s) as i32,
                    (cy + 8.0 * s) as i32,
                    (card_w - 24.0 * s) as i32,
                    (20.0 * s) as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 1.04).max(11.0),
                        bold: true,
                        color: accent,
                        align: TextAlign::Left,
                    },
                );
                let mut ry = cy + 32.0 * s;
                let kw = 104.0 * s;
                for (k, v) in &rows {
                    text.draw_text(
                        canvas,
                        k,
                        (cx + 12.0 * s) as i32,
                        ry as i32,
                        kw as i32,
                        row_h as i32,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_sz * 0.90).max(9.5),
                            bold: false,
                            color: text_mut,
                            align: TextAlign::Left,
                        },
                    );
                    text.draw_text(
                        canvas,
                        v,
                        (cx + 12.0 * s + kw) as i32,
                        ry as i32,
                        (card_w - 24.0 * s - kw).max(40.0) as i32,
                        row_h as i32,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: (small_sz * 0.90).max(9.5),
                            bold: false,
                            color: text_pri,
                            align: TextAlign::Left,
                        },
                    );
                    ry += row_h;
                }
            }
        } else {
            let msg = if let Some(err) = error_msg {
                err.to_string()
            } else if loading {
                vexel_i18n::t("view.loading")
            } else {
                vexel_i18n::t("view.empty_folder")
            };
            text.draw_text(
                canvas,
                &msg,
                (24.0 * s).round() as i32,
                vp.y + vp.h / 2 - (18.0 * s).round() as i32,
                (vp.w - (48.0 * s).round() as i32).max(100),
                (36.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz,
                    bold: false,
                    color: if error_msg.is_some() { err_col } else { text_mut },
                    align: TextAlign::Center,
                },
            );
        }

        // =====================================================================
        // 2. TOP TOOLBAR
        // =====================================================================
        canvas.fill_rect_fast(0, 0, w, tb_h, surface);
        canvas.fill_rect_fast(0, tb_h - line_t, w, line_t, border);

        let btn_h = (26.0 * s).round() as i32;
        let btn_y = (tb_h - btn_h) / 2;
        let gap = (5.0 * s).round() as i32;
        let mut lx = (8.0 * s).round() as i32;

        // Left: Prev / Next + Counter Pill
        for (lbl, hit, enabled) in [
            ("←", ViewHit::Prev, total > 1),
            ("→", ViewHit::Next, total > 1),
        ] {
            let bw = (28.0 * s).round() as i32;
            let r = Rect { x: lx, y: btn_y, w: bw, h: btn_h };
            let bg_c = if enabled && self.hovered == Some(hit) {
                hover_bg
            } else {
                bar_bg
            };
            canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, bg_c);
            canvas.stroke_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, line_t as f32, border);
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
            lx += bw + gap;
        }

        let counter_txt = if total > 0 {
            format!("{} / {}", index + 1, total)
        } else {
            "0 / 0".to_string()
        };
        let counter_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: small_sz,
            bold: true,
            color: text_sec,
            align: TextAlign::Center,
        };
        let counter_w = (text.measure_width(&counter_txt, counter_style).ceil() as i32 + (14.0 * s) as i32)
            .max((48.0 * s).round() as i32);
        text.draw_text(canvas, &counter_txt, lx, btn_y, counter_w, btn_h, counter_style);
        lx += counter_w + gap;

        // Right-side Edit + Zoom + Save Buttons (drawn right-to-left)
        let mut rx = w - (8.0 * s).round() as i32;
        let mut push_btn = |rx: &mut i32, label: &str, hit: ViewHit, highlight: bool, accent_fill: bool, enabled: bool| {
            let st = TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: small_sz,
                bold: highlight || accent_fill,
                color: text_pri,
                align: TextAlign::Center,
            };
            let tw = text.measure_width(label, st).ceil() as i32;
            let bw = (tw + (14.0 * s).round() as i32).max((34.0 * s).round() as i32);
            *rx -= bw;
            let r = Rect { x: *rx, y: btn_y, w: bw, h: btn_h };
            let hov = enabled && self.hovered == Some(hit);
            let fill = if accent_fill && enabled {
                if hov { accent.with_alpha(230) } else { accent }
            } else if hov {
                hover_bg
            } else {
                bar_bg
            };
            canvas.fill_rounded_rect(r.x as f32, r.y as f32, r.w as f32, r.h as f32, r_sm, fill);
            if !accent_fill {
                canvas.stroke_rounded_rect(
                    r.x as f32,
                    r.y as f32,
                    r.w as f32,
                    r.h as f32,
                    r_sm,
                    line_t as f32,
                    if highlight { warn_col } else { border },
                );
            }
            let fg = if !enabled {
                text_mut
            } else if accent_fill {
                accent_txt
            } else if highlight {
                warn_col
            } else {
                text_pri
            };
            text.draw_text(
                canvas,
                label,
                r.x,
                r.y,
                r.w,
                r.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: highlight || accent_fill,
                    color: fg,
                    align: TextAlign::Center,
                },
            );
            if enabled {
                self.hit_zones.push((r, hit));
            }
            *rx -= gap;
        };

        let has_img = current_img.is_some();
        let copy_lbl = vexel_i18n::t("view.btn_copy");
        let save_lbl = vexel_i18n::t("view.btn_save");
        let reset_lbl = vexel_i18n::t("view.btn_reset");
        let fit_lbl = vexel_i18n::t("view.btn_fit");
        let slide_lbl = if slideshow {
            vexel_i18n::t("view.btn_slideshow_on")
        } else {
            vexel_i18n::t("view.btn_slideshow_off")
        };
        let info_lbl = vexel_i18n::t("view.btn_info");
        let crop_lbl = vexel_i18n::t("view.btn_crop");
        push_btn(&mut rx, &copy_lbl, ViewHit::SaveCopy, false, false, has_img);
        push_btn(&mut rx, &save_lbl, ViewHit::Save, false, modified, has_img);
        if modified {
            push_btn(&mut rx, &reset_lbl, ViewHit::ResetEdits, true, false, has_img);
        }
        rx -= (4.0 * s).round() as i32;
        push_btn(&mut rx, "1:1", ViewHit::Zoom100, false, false, has_img);
        push_btn(&mut rx, &fit_lbl, ViewHit::Fit, false, false, has_img);
        rx -= (4.0 * s).round() as i32;
        push_btn(&mut rx, &slide_lbl, ViewHit::ToggleSlideshow, slideshow, false, total > 1);
        push_btn(&mut rx, &info_lbl, ViewHit::ToggleInfo, show_info, false, has_img);
        push_btn(&mut rx, &crop_lbl, ViewHit::ToggleCrop, crop_mode, false, has_img);
        rx -= (4.0 * s).round() as i32;
        push_btn(&mut rx, "⇅", ViewHit::FlipV, false, false, has_img);
        push_btn(&mut rx, "⇄", ViewHit::FlipH, false, false, has_img);
        push_btn(&mut rx, "↻ 90°", ViewHit::RotateRight, false, false, has_img);
        push_btn(&mut rx, "↺ 90°", ViewHit::RotateLeft, false, false, has_img);

        // Center-left: Current Filename + "*" modified indicator
        let name_w = (rx - lx - (8.0 * s).round() as i32).max(40);
        if let Some(img) = current_img {
            let fname = img
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let title_str = if modified {
                vexel_i18n::tf("view.modified_suffix", &[("name", &fname)])
            } else {
                fname
            };
            text.draw_text(
                canvas,
                &title_str,
                lx + (4.0 * s).round() as i32,
                btn_y,
                name_w,
                btn_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: ui_sz * 0.94,
                    bold: true,
                    color: if modified { warn_col } else { text_pri },
                    align: TextAlign::Left,
                },
            );
        }

        // =====================================================================
        // 3. BOTTOM STATUS BAR
        // =====================================================================
        let sb_y = h - sb_h;
        canvas.fill_rect_fast(0, sb_y, w, sb_h, bar_bg);
        canvas.fill_rect_fast(0, sb_y, w, line_t, border);

        let left_info = if !status_msg.is_empty() {
            status_msg.to_string()
        } else if let Some(img) = current_img {
            let zoom_pct = (zoom * 100.0).round() as u32;
            format!(
                "{} × {} px  ·  {}  ·  {}  ·  Zoom {}%",
                img.width,
                img.height,
                img.format_label,
                format_bytes(img.file_size),
                zoom_pct
            )
        } else {
            "VEXEL View".to_string()
        };

        let right_hint = "←/→ Zappen  ·  C Crop  ·  I Info  ·  F5 Diashow  ·  R/L Drehen  ·  Ctrl+S Save";
        let rw = (w as f32 * 0.52).round() as i32;
        text.draw_text(
            canvas,
            &left_info,
            (10.0 * s).round() as i32,
            sb_y,
            (w - rw - (20.0 * s).round() as i32).max(120),
            sb_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (mono_sz * 0.92).max(9.5),
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            right_hint,
            w - rw - (10.0 * s).round() as i32,
            sb_y,
            rw,
            sb_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: (small_sz * 0.86).max(9.0),
                bold: false,
                color: text_mut,
                align: TextAlign::Right,
            },
        );
    }
}

fn format_bytes(b: u64) -> String {
    if b >= 1024 * 1024 {
        format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KiB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}
