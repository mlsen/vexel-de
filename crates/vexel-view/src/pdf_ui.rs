//! Drawing of PDF mode: toolbar, optional search strip and thumbnail sidebar, the
//! continuous page viewport and the status bar. Same palette and button look as the
//! image toolbar in `ui.rs`.

use vexel_protocol::Theme;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle, UiRect};

use crate::pdf::Bitmap;
use crate::pdf_layout::PageRect;
use crate::pdf_text::SearchMatch;
use crate::pdf_view::{Fit, Load, PdfView, TextLayer, THUMB_W_LOGICAL};
use crate::toolbar::{draw_buttons, icon, IconFn, ToolButton};
use crate::ui::{Palette, Rect, STATUSBAR_H_LOGICAL, TOOLBAR_H_LOGICAL};

const SEARCH_H_LOGICAL: f32 = 38.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChromeRects {
    pub toolbar: Rect,
    pub search: Option<Rect>,
    pub sidebar: Option<Rect>,
    pub viewport: Rect,
    pub statusbar: Rect,
}

/// Splits the window (physical pixels, layout scale `s`) into the PDF-mode regions.
pub fn chrome_rects(w: i32, h: i32, s: f32, sidebar: bool, search: bool) -> ChromeRects {
    let tb_h = (TOOLBAR_H_LOGICAL as f32 * s).round() as i32;
    let sb_h = (STATUSBAR_H_LOGICAL as f32 * s).round() as i32;
    let search_h = if search {
        (SEARCH_H_LOGICAL * s).round() as i32
    } else {
        0
    };
    let top = tb_h + search_h;
    let body_h = (h - top - sb_h).max(1);
    let side_w = if sidebar {
        ((THUMB_W_LOGICAL as f32 + 36.0) * s).round() as i32
    } else {
        0
    }
    .min(w / 2);
    ChromeRects {
        toolbar: Rect {
            x: 0,
            y: 0,
            w,
            h: tb_h,
        },
        search: search.then_some(Rect {
            x: 0,
            y: tb_h,
            w,
            h: search_h,
        }),
        sidebar: sidebar.then_some(Rect {
            x: 0,
            y: top,
            w: side_w,
            h: body_h,
        }),
        viewport: Rect {
            x: side_w,
            y: top,
            w: (w - side_w).max(1),
            h: body_h,
        },
        statusbar: Rect {
            x: 0,
            y: h - sb_h,
            w,
            h: sb_h,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfHit {
    PrevPage,
    NextPage,
    ZoomIn,
    ZoomOut,
    Zoom100,
    FitWidth,
    FitPage,
    ToggleSidebar,
    ToggleSearch,
    SearchPrev,
    SearchNext,
    SearchClose,
}

pub struct PdfRenderer {
    pub hit_zones: Vec<(Rect, PdfHit)>,
    pub hovered: Option<PdfHit>,
    pub search_box: Option<UiRect>,
    pub search_clear: Option<UiRect>,
    render_scale: f32,
}

impl PdfRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            hovered: None,
            search_box: None,
            search_clear: None,
            render_scale: 1.0,
        }
    }

    pub fn hit_test(&self, logical_x: f64, logical_y: f64) -> Option<PdfHit> {
        let s = self.render_scale as f64;
        self.hit_zones
            .iter()
            .find(|(r, _)| r.contains(logical_x * s, logical_y * s))
            .map(|(_, h)| *h)
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        view: &mut PdfView,
        status_msg: &str,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.search_box = None;
        self.search_clear = None;
        self.render_scale = buf_scale;
        let pal = Palette::from_theme(theme, buf_scale);
        let rects = view.rects;
        canvas.clear(pal.vp_bg);

        match &view.load {
            Load::Ready(_) => {
                draw_pages(canvas, text, &pal, view);
                draw_scroll_hint(canvas, &pal, view);
                if let Some(side) = rects.sidebar {
                    draw_sidebar(canvas, text, &pal, view, side);
                }
            }
            Load::Loading => draw_centered_msg(
                canvas,
                text,
                &pal,
                rects.viewport,
                &vexel_i18n::t("view.pdf_loading"),
                pal.text_mut,
            ),
            Load::Failed(msg) => {
                draw_centered_msg(canvas, text, &pal, rects.viewport, msg, pal.err_col)
            }
        }

        let hint = self.draw_toolbar(canvas, text, &pal, view);
        if let Some(r) = rects.search {
            self.draw_search(canvas, text, &pal, theme, view, r);
        }
        let status = hint.as_deref().unwrap_or(status_msg);
        draw_statusbar(canvas, text, &pal, view, rects.statusbar, status);
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        pal: &Palette,
        r: Rect,
        label: &str,
        hit: PdfHit,
        active: bool,
        enabled: bool,
    ) {
        let hov = enabled && self.hovered == Some(hit);
        canvas.fill_rounded_rect(
            r.x as f32,
            r.y as f32,
            r.w as f32,
            r.h as f32,
            pal.r_sm,
            if hov { pal.hover_bg } else { pal.bar_bg },
        );
        canvas.stroke_rounded_rect(
            r.x as f32,
            r.y as f32,
            r.w as f32,
            r.h as f32,
            pal.r_sm,
            pal.line_t as f32,
            if active { pal.accent } else { pal.border },
        );
        let fg = if !enabled {
            pal.text_mut
        } else if active {
            pal.accent
        } else {
            pal.text_pri
        };
        text.draw_text(
            canvas,
            label,
            r.x,
            r.y,
            r.w,
            r.h,
            TextStyle {
                font_family: Some(&pal.ui_font),
                monospace: false,
                size: pal.small_sz,
                bold: active,
                color: fg,
                align: TextAlign::Center,
            },
        );
        if enabled {
            self.hit_zones.push((r, hit));
        }
    }

    fn draw_toolbar(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        pal: &Palette,
        view: &PdfView,
    ) -> Option<String> {
        let s = pal.s;
        let tb = view.rects.toolbar;
        canvas.fill_rect_fast(tb.x, tb.y, tb.w, tb.h, pal.surface);
        canvas.fill_rect_fast(tb.x, tb.h - pal.line_t, tb.w, pal.line_t, pal.border);
        let btn_h = (26.0 * s).round() as i32;
        let btn_y = (tb.h - btn_h) / 2;
        let gap = (5.0 * s).round() as i32;
        let ready = view.info().is_some();
        let total = view.page_count();
        let cur = view.current_page();

        let mut lx = (8.0 * s).round() as i32;
        let bw = (28.0 * s).round() as i32;
        for (lbl, hit, enabled) in [
            ("↑", PdfHit::PrevPage, ready && view.scroll_y > 0.0),
            ("↓", PdfHit::NextPage, ready && cur + 1 < total),
        ] {
            let r = Rect {
                x: lx,
                y: btn_y,
                w: bw,
                h: btn_h,
            };
            self.button(canvas, text, pal, r, lbl, hit, false, enabled);
            lx += bw + gap;
        }
        // In a narrow window the word "page" goes first.
        let narrow = (tb.w as f32) < 760.0 * s;
        let counter = if !ready {
            String::new()
        } else if narrow {
            format!("{} / {total}", cur + 1)
        } else {
            vexel_i18n::tf(
                "view.pdf_page_of",
                &[
                    ("page", &(cur + 1).to_string()),
                    ("total", &total.to_string()),
                ],
            )
        };
        let counter_style = TextStyle {
            font_family: Some(&pal.mono_font),
            monospace: true,
            size: pal.small_sz,
            bold: true,
            color: pal.text_sec,
            align: TextAlign::Center,
        };
        let counter_w = (text.measure_width(&counter, counter_style).ceil() as i32
            + (14.0 * s) as i32)
            .max((48.0 * s).round() as i32);
        text.draw_text(canvas, &counter, lx, btn_y, counter_w, btn_h, counter_style);
        lx += counter_w + gap;

        let right = tb.w - (8.0 * s).round() as i32;
        let (edge, hint) = draw_buttons(
            canvas,
            text,
            pal,
            &toolbar_buttons(pal, view, ready),
            lx,
            right,
            tb.h,
            self.hovered,
            &mut self.hit_zones,
        );

        let name = view
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name_w = edge - lx - (12.0 * s).round() as i32;
        if name_w >= (40.0 * s).round() as i32 {
            text.draw_text_ellipsized(
                canvas,
                &name,
                lx + (4.0 * s).round() as i32,
                btn_y,
                name_w,
                btn_h,
                TextStyle {
                    font_family: Some(&pal.ui_font),
                    monospace: false,
                    size: pal.ui_sz * 0.94,
                    bold: true,
                    color: pal.text_pri,
                    align: TextAlign::Left,
                },
            );
        }
        hint
    }

    fn draw_search(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        pal: &Palette,
        theme: &Theme,
        view: &mut PdfView,
        r: Rect,
    ) {
        let s = pal.s;
        canvas.fill_rect_fast(r.x, r.y, r.w, r.h, pal.bar_bg);
        canvas.fill_rect_fast(r.x, r.y + r.h - pal.line_t, r.w, pal.line_t, pal.border);
        let pad = (8.0 * s).round() as i32;
        let h = (26.0 * s).round() as i32;
        let y = r.y + (r.h - h) / 2;
        let input_w = ((320.0 * s).round() as i32).min(r.w / 2);

        let (status, status_col) = search_status(view, pal);
        let placeholder = vexel_i18n::t("view.pdf_search_placeholder");
        let has_matches;
        {
            let Some(search) = view.search.as_mut() else {
                return;
            };
            has_matches = !search.matches.is_empty();
            let res = search.input.render(
                canvas,
                text,
                (r.x + pad) as f32,
                y as f32,
                input_w as f32,
                h as f32,
                s,
                theme,
                &placeholder,
                pal.small_sz,
                None,
            );
            self.search_box = Some(res.box_rect);
            self.search_clear = res.action_rect;
        }

        let mut x = r.x + pad + input_w + pad;
        let bw = (30.0 * s).round() as i32;
        for (lbl, hit) in [("↑", PdfHit::SearchPrev), ("↓", PdfHit::SearchNext)] {
            let br = Rect { x, y, w: bw, h };
            self.button(canvas, text, pal, br, lbl, hit, false, has_matches);
            x += bw + (4.0 * s).round() as i32;
        }
        let close = Rect {
            x: r.x + r.w - pad - bw,
            y,
            w: bw,
            h,
        };
        self.button(
            canvas,
            text,
            pal,
            close,
            "×",
            PdfHit::SearchClose,
            false,
            true,
        );
        let status_w = close.x - x - 2 * pad;
        if status_w > 20 {
            text.draw_text_ellipsized(
                canvas,
                &status,
                x + pad,
                y,
                status_w,
                h,
                TextStyle {
                    font_family: Some(&pal.ui_font),
                    monospace: false,
                    size: pal.small_sz,
                    bold: false,
                    color: status_col,
                    align: TextAlign::Left,
                },
            );
        }
    }
}

/// Buttons on the right of the PDF toolbar, from right to left.
fn toolbar_buttons(pal: &Palette, view: &PdfView, ready: bool) -> [ToolButton<PdfHit>; 7] {
    let t = vexel_i18n::t;
    let on = |active: bool| active.then_some(pal.accent);
    let button = |hit, label, draw: IconFn| ToolButton::new(hit, label, Some(draw), ready);
    let zoom = format!("{}%", (view.zoom * 100.0).round() as u32);
    [
        ToolButton {
            active: on(view.search.is_some()),
            ..button(PdfHit::ToggleSearch, t("view.pdf_btn_search"), icon::search)
        },
        ToolButton {
            active: on(view.sidebar),
            expendable: 1,
            ..button(
                PdfHit::ToggleSidebar,
                t("view.pdf_btn_pages"),
                icon::sidebar,
            )
        },
        ToolButton {
            active: on(view.fit == Fit::Page),
            group: true,
            expendable: 2,
            ..button(PdfHit::FitPage, t("view.pdf_btn_fit_page"), icon::fit)
        },
        ToolButton {
            active: on(view.fit == Fit::Width),
            expendable: 3,
            ..button(
                PdfHit::FitWidth,
                t("view.pdf_btn_fit_width"),
                icon::fit_width,
            )
        },
        ToolButton {
            group: true,
            ..ToolButton::new(PdfHit::ZoomIn, "+".into(), None, ready)
        },
        ToolButton {
            widest: Some("800%"),
            ..ToolButton::new(PdfHit::Zoom100, zoom, None, ready)
        },
        ToolButton::new(PdfHit::ZoomOut, "−".into(), None, ready),
    ]
}

fn search_status(view: &PdfView, pal: &Palette) -> (String, Color) {
    let Some(search) = view.search.as_ref() else {
        return (String::new(), pal.text_sec);
    };
    match &view.text {
        TextLayer::Idle | TextLayer::Loading => {
            (vexel_i18n::t("view.pdf_search_loading"), pal.text_mut)
        }
        TextLayer::Failed(msg) => (msg.clone(), pal.err_col),
        TextLayer::Ready(pages) => {
            if pages.iter().all(|p| p.words.is_empty()) {
                (vexel_i18n::t("view.pdf_search_no_text"), pal.warn_col)
            } else if search.input.text().trim().is_empty() {
                (String::new(), pal.text_sec)
            } else if search.matches.is_empty() {
                (vexel_i18n::t("view.pdf_search_none"), pal.warn_col)
            } else {
                (
                    vexel_i18n::tf(
                        "view.pdf_search_count",
                        &[
                            ("current", &(search.current.unwrap_or(0) + 1).to_string()),
                            ("total", &search.matches.len().to_string()),
                        ],
                    ),
                    pal.text_sec,
                )
            }
        }
    }
}

/// Message in the middle of an otherwise empty viewport.
pub fn draw_centered_msg(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    vp: Rect,
    msg: &str,
    color: Color,
) {
    let s = pal.s;
    let style = TextStyle {
        font_family: Some(&pal.ui_font),
        monospace: false,
        size: pal.ui_sz,
        bold: false,
        color,
        align: TextAlign::Center,
    };
    // Wrapped: poppler error details can be long.
    let max_w = (vp.w - (48.0 * s).round() as i32).clamp(100, (760.0 * s) as i32);
    let w = (text.measure_width(msg, style).ceil() as i32 + 4).min(max_w);
    let h = text.measure_wrapped_height(msg, w, 1.3, style).min(vp.h);
    text.draw_text_wrapped(
        canvas,
        msg,
        vp.x + (vp.w - w) / 2,
        vp.y + (vp.h - h) / 2,
        w,
        h.max(1),
        1.3,
        style,
    );
}

fn fill_clipped(canvas: &mut Canvas, clip: Rect, x: i32, y: i32, w: i32, h: i32, color: Color) {
    let x0 = x.max(clip.x);
    let y0 = y.max(clip.y);
    let x1 = (x + w).min(clip.x + clip.w);
    let y1 = (y + h).min(clip.y + clip.h);
    if x1 > x0 && y1 > y0 {
        canvas.fill_rect_fast(x0, y0, x1 - x0, y1 - y0, color);
    }
}

/// Paper with a soft shadow, then the best bitmap we have (sharp page, else the blurry
/// thumbnail as a stand-in), scaled into the page rectangle.
#[allow(clippy::too_many_arguments)]
fn draw_paper(
    canvas: &mut Canvas,
    clip: Rect,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bmp: Option<&Bitmap>,
    s: f32,
) {
    let sh = (2.0 * s).round().max(1.0) as i32;
    fill_clipped(canvas, clip, x + sh, y + sh, w, h, Color::rgba(0, 0, 0, 70));
    fill_clipped(canvas, clip, x, y, w, h, Color::WHITE);
    if let Some(b) = bmp {
        canvas.blit_rgba_viewport(
            &b.rgba,
            b.width,
            b.height,
            clip.x.max(x),
            clip.y.max(y),
            (clip.x + clip.w).min(x + w) - clip.x.max(x),
            (clip.y + clip.h).min(y + h) - clip.y.max(y),
            x as f64,
            y as f64,
            w as f64 / b.width.max(1) as f64,
            Color::WHITE,
            Color::WHITE,
        );
    }
}

fn screen_rect(vp: Rect, r: &PageRect, scroll_x: f64, scroll_y: f64) -> (i32, i32, i32, i32) {
    (
        (vp.x as f64 + r.x - scroll_x).round() as i32,
        (vp.y as f64 + r.y - scroll_y).round() as i32,
        r.w as i32,
        r.h as i32,
    )
}

fn draw_pages(canvas: &mut Canvas, text: &mut TextEngine, pal: &Palette, view: &PdfView) {
    let Some(info) = view.info() else {
        return;
    };
    let vp = view.rects.viewport;
    let s = pal.s;
    let current_match = view
        .search
        .as_ref()
        .and_then(|sr| sr.current.and_then(|i| sr.matches.get(i)));
    for p in view.layout.visible(view.scroll_y, vp.h as f64) {
        let r = &view.layout.rects[p];
        let (x, y, w, h) = screen_rect(vp, r, view.scroll_x, view.scroll_y);
        let bmp = view.pages.get(&p).or_else(|| view.thumbs.get(&p));
        draw_paper(canvas, vp, x, y, w, h, bmp, s);
        if bmp.is_none() {
            let (msg, col) = match view.page_errors.get(&p) {
                Some(err) => (err.clone(), pal.err_col),
                None => ((p + 1).to_string(), Color::rgba(150, 150, 150, 255)),
            };
            let ty = (y + h / 2 - (14.0 * s) as i32).clamp(vp.y, vp.y + vp.h - (28.0 * s) as i32);
            text.draw_text(
                canvas,
                &msg,
                x.max(vp.x),
                ty,
                w.min(vp.w),
                (28.0 * s) as i32,
                TextStyle {
                    font_family: Some(&pal.ui_font),
                    monospace: false,
                    size: pal.ui_sz,
                    bold: false,
                    color: col,
                    align: TextAlign::Center,
                },
            );
        }
        if let Some(search) = view.search.as_ref() {
            let k = r.w / info.pages[p].w_pt;
            for m in search.matches.iter().filter(|m| m.page == p) {
                let is_current = current_match.is_some_and(|c| std::ptr::eq(c, m));
                draw_match(canvas, vp, x, y, k, m, is_current, pal);
            }
        }
    }
}

/// Slim position indicator on the right edge of the viewport (not interactive).
fn draw_scroll_hint(canvas: &mut Canvas, pal: &Palette, view: &PdfView) {
    let vp = view.rects.viewport;
    let doc_h = view.layout.height;
    let vh = vp.h as f64;
    if doc_h <= vh + 0.5 {
        return;
    }
    let s = pal.s;
    let w = (4.0 * s).round().max(2.0);
    let min_h = 24.0 * s as f64;
    let thumb_h = (vh * vh / doc_h).max(min_h).min(vh);
    let frac = (view.scroll_y / (doc_h - vh)).clamp(0.0, 1.0);
    let y = vp.y as f64 + frac * (vh - thumb_h);
    let x = (vp.x + vp.w) as f32 - w - 3.0 * s;
    canvas.fill_rounded_rect(
        x,
        y as f32,
        w,
        thumb_h as f32,
        w * 0.5,
        pal.text_mut.with_alpha(150),
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_match(
    canvas: &mut Canvas,
    vp: Rect,
    x: i32,
    y: i32,
    k: f64,
    m: &SearchMatch,
    current: bool,
    pal: &Palette,
) {
    let col = if current {
        pal.accent.with_alpha(110)
    } else {
        Color::rgba(250, 204, 21, 90)
    };
    for q in &m.rects {
        let rx = x + (q[0] * k).floor() as i32;
        let ry = y + (q[1] * k).floor() as i32;
        let rw = ((q[2] - q[0]) * k).ceil() as i32 + 1;
        let rh = ((q[3] - q[1]) * k).ceil() as i32 + 1;
        fill_clipped(canvas, vp, rx, ry, rw, rh, col);
    }
}

fn draw_sidebar(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    view: &PdfView,
    side: Rect,
) {
    let s = pal.s;
    canvas.fill_rect_fast(side.x, side.y, side.w, side.h, pal.bar_bg);
    canvas.fill_rect_fast(
        side.x + side.w - pal.line_t,
        side.y,
        pal.line_t,
        side.h,
        pal.border,
    );
    let cur = view.current_page();
    let label_h = (18.0 * s).round() as i32;
    for p in view
        .thumb_layout
        .visible(view.sidebar_scroll, side.h as f64 + label_h as f64)
    {
        let r = &view.thumb_layout.rects[p];
        let (x, y, w, h) = screen_rect(side, r, 0.0, view.sidebar_scroll);
        if p == cur {
            let b = (3.0 * s).round() as i32;
            fill_clipped(canvas, side, x - b, y - b, w + 2 * b, h + 2 * b, pal.accent);
        }
        draw_paper(canvas, side, x, y, w, h, view.thumbs.get(&p), s);
        let ly = y + h + (4.0 * s).round() as i32;
        if ly >= side.y && ly + label_h <= side.y + side.h {
            text.draw_text(
                canvas,
                &(p + 1).to_string(),
                side.x,
                ly,
                side.w,
                label_h,
                TextStyle {
                    font_family: Some(&pal.mono_font),
                    monospace: true,
                    size: pal.small_sz * 0.9,
                    bold: p == cur,
                    color: if p == cur { pal.accent } else { pal.text_sec },
                    align: TextAlign::Center,
                },
            );
        }
    }
}

fn draw_statusbar(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    view: &PdfView,
    sb: Rect,
    status_msg: &str,
) {
    let s = pal.s;
    canvas.fill_rect_fast(sb.x, sb.y, sb.w, sb.h, pal.bar_bg);
    canvas.fill_rect_fast(sb.x, sb.y, sb.w, pal.line_t, pal.border);
    let left = if !status_msg.is_empty() {
        status_msg.to_string()
    } else if view.info().is_some() {
        vexel_i18n::tf(
            "view.pdf_status_info",
            &[
                ("pages", &view.page_count().to_string()),
                ("zoom", &((view.zoom * 100.0).round() as u32).to_string()),
            ],
        )
    } else {
        "VEXEL View".to_string()
    };
    let rw = (sb.w as f32 * 0.56).round() as i32;
    text.draw_text_ellipsized(
        canvas,
        &left,
        (10.0 * s).round() as i32,
        sb.y,
        (sb.w - rw - (20.0 * s).round() as i32).max(120),
        sb.h,
        TextStyle {
            font_family: Some(&pal.mono_font),
            monospace: true,
            size: (pal.mono_sz * 0.92).max(9.5),
            bold: false,
            color: pal.text_sec,
            align: TextAlign::Left,
        },
    );
    text.draw_text_ellipsized(
        canvas,
        &vexel_i18n::t("view.pdf_status_keys"),
        sb.w - rw - (10.0 * s).round() as i32,
        sb.y,
        rw,
        sb.h,
        TextStyle {
            font_family: Some(&pal.mono_font),
            monospace: true,
            size: (pal.small_sz * 0.86).max(9.0),
            bold: false,
            color: pal.text_mut,
            align: TextAlign::Right,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_rects_tile_the_window() {
        let plain = chrome_rects(1000, 800, 2.0, false, false);
        assert_eq!(plain.viewport.x, 0);
        assert_eq!(plain.viewport.y, plain.toolbar.h);
        assert_eq!(
            plain.viewport.y + plain.viewport.h,
            plain.statusbar.y,
            "viewport ends at the status bar"
        );
        let full = chrome_rects(1000, 800, 2.0, true, true);
        let side = full.sidebar.expect("sidebar");
        let search = full.search.expect("search");
        assert_eq!(search.y, full.toolbar.h);
        assert_eq!(full.viewport.y, search.y + search.h);
        assert_eq!(full.viewport.x, side.w);
        assert_eq!(full.viewport.w + side.w, 1000);
        assert_eq!(side.y + side.h, full.statusbar.y);
    }

    #[test]
    fn toolbar_never_overlaps_in_narrow_windows() {
        vexel_i18n::init();
        let theme: Theme =
            toml::from_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        let mut text = TextEngine::new();
        let mut view = PdfView::open("/nonexistent/a.pdf".into(), std::sync::Arc::new(|| {}));
        let page = crate::pdf::PageSize {
            w_pt: 595.0,
            h_pt: 842.0,
        };
        view.load = Load::Ready(crate::pdf::PdfInfo {
            pages: vec![page; 1234],
        });
        for lang in ["de", "en"] {
            vexel_i18n::set_locale(lang);
            for scale in [1.0f64, 1.5, 2.0] {
                for logical in [480.0, 520.0, 640.0, 960.0, 1600.0] {
                    let w = (logical * scale) as u32;
                    let mut canvas = Canvas::new(w, 700).unwrap();
                    view.sync_window(w, 700, scale);
                    let mut r = PdfRenderer::new();
                    r.render(&mut canvas, &mut text, &theme, &mut view, "", scale as f32);
                    let mut rects: Vec<Rect> = r.hit_zones.iter().map(|(r, _)| *r).collect();
                    rects.sort_by_key(|r| r.x);
                    assert!(rects.len() >= 7, "{lang} {logical}@{scale}: {rects:?}");
                    for pair in rects.windows(2) {
                        assert!(
                            pair[0].x + pair[0].w <= pair[1].x,
                            "{lang} {logical}@{scale}: {pair:?}"
                        );
                    }
                }
            }
        }
        vexel_i18n::init();
    }
}
