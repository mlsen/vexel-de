use vexel_protocol::{Appearance, Theme};
use vexel_ui::{
    draw_choice_modal, draw_confirm_modal, Canvas, Color, TextAlign, TextEngine, TextStyle, UiRect,
};

use crate::loader::DecodedImage;

pub const TOOLBAR_H_LOGICAL: i32 = 38;
pub const STATUSBAR_H_LOGICAL: i32 = 26;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
    ApplyCrop,
    CancelCrop,
    ToggleInfo,
    ToggleSlideshow,
    Fit,
    Zoom100,
    ResetEdits,
    Save,
    SaveCopy,
}

/// Question shown over the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question {
    /// Leave the edited image without saving?
    Discard,
    /// The file holds more than the image on screen: save a copy instead?
    CopyInstead,
    /// Another program has changed the file: overwrite it all the same?
    ReplaceChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Confirm,
    /// The way out in the middle: save under another name.
    Copy,
    Cancel,
}

pub type DamageBox = (i32, i32, i32, i32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderDamage {
    Full,
    Partial(Vec<DamageBox>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewportCacheKey {
    w: u32,
    h: u32,
    buf_scale_bits: u32,
    img_gen: u64,
    zoom_bits: u64,
    pan_x_bits: u64,
    pan_y_bits: u64,
    theme_gen: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ChromeCacheKey {
    w: u32,
    h: u32,
    buf_scale_bits: u32,
    img_gen: u64,
    index: usize,
    total: usize,
    modified: bool,
    zoom_pct: u32,
    crop_mode: bool,
    show_info: bool,
    slideshow: bool,
    status_msg: String,
    toolbar_hovered: Option<ViewHit>,
    theme_gen: u64,
}

pub(crate) struct Palette {
    pub(crate) surface: Color,
    pub(crate) bar_bg: Color,
    pub(crate) border: Color,
    pub(crate) accent: Color,
    pub(crate) accent_txt: Color,
    pub(crate) text_pri: Color,
    pub(crate) text_sec: Color,
    pub(crate) text_mut: Color,
    pub(crate) warn_col: Color,
    pub(crate) err_col: Color,
    pub(crate) hover_bg: Color,
    pub(crate) checker_a: Color,
    pub(crate) checker_b: Color,
    pub(crate) vp_bg: Color,
    pub(crate) ui_font: String,
    pub(crate) mono_font: String,
    pub(crate) ui_sz: f32,
    pub(crate) small_sz: f32,
    pub(crate) mono_sz: f32,
    pub(crate) r_sm: f32,
    pub(crate) line_t: i32,
    pub(crate) s: f32,
}

impl Palette {
    pub(crate) fn from_theme(theme: &Theme, buf_scale: f32) -> Self {
        let s = vexel_ui::ui_layout_scale(buf_scale);
        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(16, 18, 24, 255));
        let is_light = theme.meta.appearance == Appearance::Light;
        Self {
            surface: Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255)),
            bar_bg: Color::from_hex_or(&theme.colors.taskbar, Color::rgba(17, 19, 25, 255)),
            border: Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255)),
            accent: Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255)),
            accent_txt: Color::from_hex_or(&theme.colors.accent_text, Color::WHITE),
            text_pri: Color::from_hex_or(&theme.colors.text_primary, Color::WHITE),
            text_sec: Color::from_hex_or(
                &theme.colors.text_secondary,
                Color::rgba(154, 163, 181, 255),
            ),
            text_mut: Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255)),
            warn_col: Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255)),
            err_col: Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255)),
            hover_bg: if is_light {
                Color::rgba(15, 23, 42, 16)
            } else {
                Color::rgba(255, 255, 255, 18)
            },
            checker_a: if is_light {
                Color::rgba(226, 230, 238, 255)
            } else {
                Color::rgba(36, 40, 52, 255)
            },
            checker_b: if is_light {
                Color::rgba(244, 246, 250, 255)
            } else {
                Color::rgba(26, 30, 40, 255)
            },
            vp_bg: if is_light {
                bg
            } else {
                Color::rgba(13, 15, 21, 255)
            },
            ui_font: theme.typography.ui_font.clone(),
            mono_font: theme.typography.mono_font.clone(),
            ui_sz: (theme.typography.base_size * s * 0.92).clamp(11.0, 36.0),
            small_sz: (theme.typography.base_size * s * 0.80).clamp(10.0, 30.0),
            mono_sz: (theme.typography.mono_size * s * 0.84).clamp(10.0, 30.0),
            r_sm: (4.0 * s).clamp(3.0, 8.0),
            line_t: (1.0 * s).round().max(1.0) as i32,
            s,
        }
    }
}

pub struct ViewRenderer {
    pub hit_zones: Vec<(Rect, ViewHit)>,
    pub hovered: Option<ViewHit>,
    pub hovered_answer: Option<Answer>,
    pub answer_rects: Vec<(UiRect, Answer)>,
    pub render_scale: f32,
    pub viewport_phys: Rect,

    // Pre-rendered crop-mode base buffers (same fast pipeline as vexel-shot):
    // avoids rescaling the full image & re-dimming the viewport on every mouse move.
    base_bright: Option<Canvas>,
    base_dimmed: Option<Canvas>,
    vp_key: Option<ViewportCacheKey>,
    chrome_key: Option<ChromeCacheKey>,
    toolbar_hit_zones: Vec<(Rect, ViewHit)>,
    /// `Some(true)` = working canvas holds dimmed crop base; `Some(false)` = bright base; `None` = non-crop.
    canvas_mode: Option<bool>,
    prev_crop_box: Option<DamageBox>,
    prev_pill_box: Option<DamageBox>,
    prev_info_box: Option<DamageBox>,
}

impl ViewRenderer {
    pub fn new() -> Self {
        Self {
            hit_zones: Vec::new(),
            hovered: None,
            hovered_answer: None,
            answer_rects: Vec::new(),
            render_scale: 2.0,
            viewport_phys: Rect {
                x: 0,
                y: 76,
                w: 1600,
                h: 900,
            },
            base_bright: None,
            base_dimmed: None,
            vp_key: None,
            chrome_key: None,
            toolbar_hit_zones: Vec::new(),
            canvas_mode: None,
            prev_crop_box: None,
            prev_pill_box: None,
            prev_info_box: None,
        }
    }

    fn clear_crop_cache(&mut self) {
        self.base_bright = None;
        self.base_dimmed = None;
        self.vp_key = None;
        self.chrome_key = None;
        self.toolbar_hit_zones.clear();
        self.canvas_mode = None;
        self.prev_crop_box = None;
        self.prev_pill_box = None;
        self.prev_info_box = None;
    }

    pub fn invalidate_canvas_cache(&mut self) {
        self.canvas_mode = None;
        self.prev_crop_box = None;
        self.prev_pill_box = None;
        self.prev_info_box = None;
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

    /// Button of the open question under a point in buffer pixels.
    pub fn answer_at(&self, px: f32, py: f32) -> Option<Answer> {
        self.answer_rects
            .iter()
            .find(|(r, _)| r.contains(px, py))
            .map(|(_, a)| *a)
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
        img_gen: u64,
        theme_gen: u64,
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
        question: Option<Question>,
        name: &str,
        status_msg: &str,
        buf_scale: f32,
    ) -> RenderDamage {
        self.hit_zones.clear();
        self.answer_rects.clear();
        self.render_scale = buf_scale;

        let pal = Palette::from_theme(theme, buf_scale);
        let w_u32 = canvas.width();
        let h_u32 = canvas.height();
        let w = w_u32 as i32;
        let h = h_u32 as i32;
        let tb_h = (TOOLBAR_H_LOGICAL as f32 * pal.s).round() as i32;
        let sb_h = (STATUSBAR_H_LOGICAL as f32 * pal.s).round() as i32;
        let vp = Self::viewport_rect_for(w, h, pal.s);
        self.viewport_phys = vp;

        // =====================================================================
        // FAST INCREMENTAL CROP-MODE PIPELINE (pre-rendered bright + dimmed base)
        // =====================================================================
        if crop_mode && question.is_none() {
            if let Some(img) = current_img {
                let vp_key = ViewportCacheKey {
                    w: w_u32,
                    h: h_u32,
                    buf_scale_bits: pal.s.to_bits(),
                    img_gen,
                    zoom_bits: zoom.to_bits(),
                    pan_x_bits: pan_x.to_bits(),
                    pan_y_bits: pan_y.to_bits(),
                    theme_gen,
                };
                let toolbar_hovered = match self.hovered {
                    Some(ViewHit::ApplyCrop) | Some(ViewHit::CancelCrop) => None,
                    other => other,
                };
                let chrome_key = ChromeCacheKey {
                    w: w_u32,
                    h: h_u32,
                    buf_scale_bits: pal.s.to_bits(),
                    img_gen,
                    index,
                    total,
                    modified,
                    zoom_pct: (zoom * 100.0).round() as u32,
                    crop_mode,
                    show_info,
                    slideshow,
                    status_msg: status_msg.to_string(),
                    toolbar_hovered,
                    theme_gen,
                };

                let vp_changed = self.vp_key.as_ref() != Some(&vp_key)
                    || self.base_bright.is_none()
                    || self.base_dimmed.is_none();

                let mut buffers_ready = true;
                if vp_changed {
                    let bright_needs_alloc = self
                        .base_bright
                        .as_ref()
                        .map(|c| c.width() != w_u32 || c.height() != h_u32)
                        .unwrap_or(true);
                    if bright_needs_alloc {
                        self.base_bright = Canvas::new(w_u32, h_u32);
                    }
                    let dimmed_needs_alloc = self
                        .base_dimmed
                        .as_ref()
                        .map(|c| c.width() != w_u32 || c.height() != h_u32)
                        .unwrap_or(true);
                    if dimmed_needs_alloc {
                        self.base_dimmed = Canvas::new(w_u32, h_u32);
                    }

                    if let (Some(bright), Some(dimmed)) =
                        (self.base_bright.as_mut(), self.base_dimmed.as_mut())
                    {
                        bright.clear(pal.vp_bg);
                        bright.blit_rgba_viewport(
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
                            pal.checker_a,
                            pal.checker_b,
                        );
                        dimmed.copy_from(bright);
                        dimmed.fill_rect_fast(vp.x, vp.y, vp.w, vp.h, Color::rgba(0, 0, 0, 130));
                        self.vp_key = Some(vp_key);
                    } else {
                        buffers_ready = false;
                    }
                }

                if buffers_ready {
                    let mut dirty_rects: Vec<DamageBox> = Vec::with_capacity(8);
                    let want_dimmed = crop_rect.is_some();
                    let full_copy = vp_changed || self.canvas_mode != Some(want_dimmed);
                    let chrome_changed =
                        vp_changed || self.chrome_key.as_ref() != Some(&chrome_key);

                    if chrome_changed {
                        self.toolbar_hit_zones.clear();
                        if let (Some(bright), Some(dimmed)) =
                            (self.base_bright.as_mut(), self.base_dimmed.as_mut())
                        {
                            draw_toolbar(
                                bright,
                                text,
                                &pal,
                                w,
                                tb_h,
                                Some(img),
                                index,
                                total,
                                modified,
                                crop_mode,
                                show_info,
                                slideshow,
                                toolbar_hovered,
                                &mut self.toolbar_hit_zones,
                            );
                            draw_statusbar(
                                bright,
                                text,
                                &pal,
                                w,
                                h,
                                sb_h,
                                Some(img),
                                zoom,
                                status_msg,
                            );
                            dimmed.copy_rect_from(bright, 0, 0, w, tb_h);
                            dimmed.copy_rect_from(bright, 0, h - sb_h, w, sb_h);
                            if !full_copy {
                                canvas.copy_rect_from(bright, 0, 0, w, tb_h);
                                canvas.copy_rect_from(bright, 0, h - sb_h, w, sb_h);
                                dirty_rects.push((0, 0, w, tb_h));
                                dirty_rects.push((0, h - sb_h, w, sb_h));
                            }
                        }
                        self.chrome_key = Some(chrome_key);
                    }

                    // Always restore toolbar hit zones even when toolbar was not redrawn.
                    self.hit_zones.extend_from_slice(&self.toolbar_hit_zones);

                    if let (Some(base_bright), Some(base_dimmed)) =
                        (self.base_bright.as_ref(), self.base_dimmed.as_ref())
                    {
                        let restore_src = if want_dimmed {
                            base_dimmed
                        } else {
                            base_bright
                        };
                        if full_copy {
                            canvas.copy_from(restore_src);
                            self.canvas_mode = Some(want_dimmed);
                            self.prev_crop_box = None;
                            self.prev_pill_box = None;
                            self.prev_info_box = None;
                        } else {
                            if let Some(b) = self.prev_crop_box.take() {
                                canvas.copy_rect_from(restore_src, b.0, b.1, b.2, b.3);
                                dirty_rects.push(b);
                            }
                            if let Some(b) = self.prev_pill_box.take() {
                                canvas.copy_rect_from(restore_src, b.0, b.1, b.2, b.3);
                                dirty_rects.push(b);
                            }
                            if let Some(b) = self.prev_info_box.take() {
                                canvas.copy_rect_from(restore_src, b.0, b.1, b.2, b.3);
                                dirty_rects.push(b);
                            }
                        }

                        if let Some(rect) = crop_rect {
                            let (crop_box, pill_box) = draw_crop_selection(
                                canvas,
                                base_bright,
                                text,
                                &pal,
                                vp,
                                zoom,
                                pan_x,
                                pan_y,
                                rect,
                                self.hovered,
                                &mut self.hit_zones,
                            );
                            if let Some(b) = crop_box {
                                self.prev_crop_box = Some(b);
                                dirty_rects.push(b);
                            }
                            if let Some(b) = pill_box {
                                self.prev_pill_box = Some(b);
                                dirty_rects.push(b);
                            }
                        } else if let Some(b) = draw_crop_hint_banner(canvas, text, &pal, vp) {
                            self.prev_pill_box = Some(b);
                            dirty_rects.push(b);
                        }

                        if show_info {
                            if let Some(b) = draw_info_card(canvas, text, &pal, vp, img, exif_tags)
                            {
                                self.prev_info_box = Some(b);
                                dirty_rects.push(b);
                            }
                        }

                        return if full_copy {
                            RenderDamage::Full
                        } else {
                            RenderDamage::Partial(dirty_rects)
                        };
                    }
                }
            }
        }

        // =====================================================================
        // STANDARD FULL-FRAME RENDER PATH (non-crop, empty/loading, or modal)
        // =====================================================================
        self.clear_crop_cache();
        canvas.clear(pal.vp_bg);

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
                pal.checker_a,
                pal.checker_b,
            );

            if show_info {
                draw_info_card(canvas, text, &pal, vp, img, exif_tags);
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
                (24.0 * pal.s).round() as i32,
                vp.y + vp.h / 2 - (18.0 * pal.s).round() as i32,
                (vp.w - (48.0 * pal.s).round() as i32).max(100),
                (36.0 * pal.s).round() as i32,
                TextStyle {
                    font_family: Some(&pal.ui_font),
                    monospace: false,
                    size: pal.ui_sz,
                    bold: false,
                    color: if error_msg.is_some() {
                        pal.err_col
                    } else {
                        pal.text_mut
                    },
                    align: TextAlign::Center,
                },
            );
        }

        draw_toolbar(
            canvas,
            text,
            &pal,
            w,
            tb_h,
            current_img,
            index,
            total,
            modified,
            crop_mode,
            show_info,
            slideshow,
            self.hovered,
            &mut self.hit_zones,
        );
        draw_statusbar(
            canvas,
            text,
            &pal,
            w,
            h,
            sb_h,
            current_img,
            zoom,
            status_msg,
        );

        if let Some(question) = question {
            let (w, h, s) = (w as f32, h as f32, pal.s);
            let cancel_lbl = vexel_i18n::t("ux.btn_cancel");
            let hovered = |answer| self.hovered_answer == Some(answer);
            self.answer_rects = if question == Question::ReplaceChanged {
                let (confirm, copy, cancel) = draw_choice_modal(
                    canvas,
                    text,
                    w,
                    h,
                    s,
                    theme,
                    &vexel_i18n::t("view.changed_title"),
                    &vexel_i18n::tf("view.changed_msg", &[("name", name)]),
                    &vexel_i18n::t("view.btn_overwrite"),
                    &vexel_i18n::t("view.btn_save_as_copy"),
                    &cancel_lbl,
                    true,
                    hovered(Answer::Confirm),
                    hovered(Answer::Copy),
                    hovered(Answer::Cancel),
                );
                vec![
                    (confirm, Answer::Confirm),
                    (copy, Answer::Copy),
                    (cancel, Answer::Cancel),
                ]
            } else {
                let discard = question == Question::Discard;
                let (title, msg, ok) = if discard {
                    (
                        vexel_i18n::t("ux.confirm_unsaved_title"),
                        vexel_i18n::t("ux.confirm_unsaved_msg"),
                        vexel_i18n::t("ux.btn_discard"),
                    )
                } else {
                    (
                        vexel_i18n::t("view.many_images_title"),
                        vexel_i18n::tf("view.many_images_msg", &[("name", name)]),
                        vexel_i18n::t("view.btn_save_as_copy"),
                    )
                };
                let (confirm, cancel) = draw_confirm_modal(
                    canvas,
                    text,
                    w,
                    h,
                    s,
                    theme,
                    &title,
                    &msg,
                    &ok,
                    &cancel_lbl,
                    discard,
                    hovered(Answer::Confirm),
                    hovered(Answer::Cancel),
                );
                vec![(confirm, Answer::Confirm), (cancel, Answer::Cancel)]
            };
        }

        RenderDamage::Full
    }
}

fn fill_rect_clipped(
    canvas: &mut Canvas,
    clip: Rect,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: Color,
) {
    let x0 = x.max(clip.x);
    let y0 = y.max(clip.y);
    let x1 = (x + w).min(clip.x + clip.w);
    let y1 = (y + h).min(clip.y + clip.h);
    if x1 > x0 && y1 > y0 {
        canvas.fill_rect_fast(x0, y0, x1 - x0, y1 - y0, color);
    }
}

fn clamp_box_to_rect(bx: i32, by: i32, bw: i32, bh: i32, clip: Rect) -> Option<DamageBox> {
    let x0 = bx.max(clip.x);
    let y0 = by.max(clip.y);
    let x1 = (bx + bw).min(clip.x + clip.w);
    let y1 = (by + bh).min(clip.y + clip.h);
    if x1 > x0 && y1 > y0 {
        Some((x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_crop_selection(
    canvas: &mut Canvas,
    base_bright: &Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    vp: Rect,
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
    crop_rect: (f64, f64, f64, f64),
    hovered: Option<ViewHit>,
    hit_zones: &mut Vec<(Rect, ViewHit)>,
) -> (Option<DamageBox>, Option<DamageBox>) {
    let s = pal.s;
    let (ix0, iy0, ix1, iy1) = crop_rect;
    let sx0 = (vp.x as f64 + pan_x + ix0.min(ix1) * zoom).round() as i32;
    let sy0 = (vp.y as f64 + pan_y + iy0.min(iy1) * zoom).round() as i32;
    let sx1 = (vp.x as f64 + pan_x + ix0.max(ix1) * zoom).round() as i32;
    let sy1 = (vp.y as f64 + pan_y + iy0.max(iy1) * zoom).round() as i32;

    // 1. Reveal bright interior from cached un-dimmed base via fast row memcpy
    let cx0 = sx0.clamp(vp.x, vp.x + vp.w);
    let cy0 = sy0.clamp(vp.y, vp.y + vp.h);
    let cx1 = sx1.clamp(vp.x, vp.x + vp.w);
    let cy1 = sy1.clamp(vp.y, vp.y + vp.h);
    if cx1 > cx0 && cy1 > cy0 {
        canvas.copy_rect_from(base_bright, cx0, cy0, cx1 - cx0, cy1 - cy0);
    }

    // 2. Crisp 4-edge selection frame + 8 corner/edge resize handles (zero path allocation)
    let rw = (sx1 - sx0).max(2);
    let rh = (sy1 - sy0).max(2);
    let rx1 = sx0 + rw;
    let ry1 = sy0 + rh;
    let bt = (2.0 * s).round().max(2.0) as i32;
    fill_rect_clipped(canvas, vp, sx0 - bt, sy0 - bt, rw + bt * 2, bt, pal.accent);
    fill_rect_clipped(canvas, vp, sx0 - bt, ry1, rw + bt * 2, bt, pal.accent);
    fill_rect_clipped(canvas, vp, sx0 - bt, sy0, bt, rh, pal.accent);
    fill_rect_clipped(canvas, vp, rx1, sy0, bt, rh, pal.accent);

    let hs = (8.0 * s).round().max(6.0) as i32;
    let half = hs / 2;
    let hb = (1.0 * s).round().max(1.0) as i32;
    let mid_x = sx0 + rw / 2;
    let mid_y = sy0 + rh / 2;
    for (hx, hy) in [
        (sx0, sy0),
        (mid_x, sy0),
        (rx1, sy0),
        (rx1, mid_y),
        (rx1, ry1),
        (mid_x, ry1),
        (sx0, ry1),
        (sx0, mid_y),
    ] {
        fill_rect_clipped(
            canvas,
            vp,
            hx - half - hb,
            hy - half - hb,
            hs + hb * 2,
            hs + hb * 2,
            pal.accent,
        );
        fill_rect_clipped(canvas, vp, hx - half, hy - half, hs, hs, Color::WHITE);
    }

    let pad = (half + hb + 1).max(bt) + 1;
    let crop_box = clamp_box_to_rect(sx0 - pad, sy0 - pad, rw + pad * 2, rh + pad * 2, vp);

    // 3. Floating dimension + Apply/Cancel pill
    let rw_px = (ix1 - ix0).abs().round() as u32;
    let rh_px = (iy1 - iy0).abs().round() as u32;
    let dim_lbl = format!(
        "{rw_px} × {rh_px} px  {}",
        vexel_i18n::t("ux.view_crop_hint")
    );
    let apply_lbl = vexel_i18n::t("ux.btn_apply");
    let cancel_lbl = vexel_i18n::t("ux.btn_cancel");
    let pill_h = 26.0 * s;
    let apply_w = 72.0 * s;
    let cancel_w = 72.0 * s;
    let info_w = (220.0 * s).min((vp.w as f32 - apply_w - cancel_w - 36.0 * s).max(110.0 * s));
    let total_w = info_w + apply_w + cancel_w + 16.0 * s;
    let vp_r = (vp.x + vp.w) as f32;
    let vp_b = (vp.y + vp.h) as f32;
    let px = (sx0 as f32).clamp(
        vp.x as f32 + 8.0,
        (vp_r - total_w - 8.0).max(vp.x as f32 + 8.0),
    );
    let py = if (sy0 as f32) - pill_h - 8.0 * s >= vp.y as f32 + 4.0 {
        (sy0 as f32) - pill_h - 8.0 * s
    } else {
        ((ry1 as f32) + 8.0 * s)
            .min(vp_b - pill_h - 6.0 * s)
            .max(vp.y as f32 + 4.0)
    };
    canvas.fill_rounded_rect(
        px,
        py,
        total_w,
        pill_h,
        pal.r_sm,
        pal.bar_bg.with_alpha(238),
    );
    canvas.stroke_rounded_rect(px, py, total_w, pill_h, pal.r_sm, 1.0, pal.accent);
    text.draw_text_ellipsized(
        canvas,
        &dim_lbl,
        (px + 6.0 * s) as i32,
        py as i32,
        (info_w - 8.0 * s) as i32,
        pill_h as i32,
        TextStyle {
            font_family: Some(&pal.mono_font),
            monospace: true,
            size: (pal.small_sz * 0.88).max(9.5),
            bold: true,
            color: pal.text_pri,
            align: TextAlign::Left,
        },
    );
    let app_x = px + info_w + 4.0 * s;
    let app_r = Rect {
        x: app_x.round() as i32,
        y: (py + 2.0 * s).round() as i32,
        w: apply_w.round() as i32,
        h: (pill_h - 4.0 * s).round() as i32,
    };
    canvas.fill_rounded_rect(
        app_r.x as f32,
        app_r.y as f32,
        app_r.w as f32,
        app_r.h as f32,
        pal.r_sm,
        if hovered == Some(ViewHit::ApplyCrop) {
            pal.accent
        } else {
            pal.accent.with_alpha(220)
        },
    );
    text.draw_text(
        canvas,
        &apply_lbl,
        app_r.x,
        app_r.y,
        app_r.w,
        app_r.h,
        TextStyle {
            font_family: Some(&pal.ui_font),
            monospace: false,
            size: (pal.small_sz * 0.90).max(9.5),
            bold: true,
            color: pal.accent_txt,
            align: TextAlign::Center,
        },
    );
    hit_zones.push((app_r, ViewHit::ApplyCrop));

    let can_x = app_x + apply_w + 4.0 * s;
    let can_r = Rect {
        x: can_x.round() as i32,
        y: (py + 2.0 * s).round() as i32,
        w: cancel_w.round() as i32,
        h: (pill_h - 4.0 * s).round() as i32,
    };
    canvas.fill_rounded_rect(
        can_r.x as f32,
        can_r.y as f32,
        can_r.w as f32,
        can_r.h as f32,
        pal.r_sm,
        if hovered == Some(ViewHit::CancelCrop) {
            pal.hover_bg
        } else {
            pal.surface
        },
    );
    text.draw_text(
        canvas,
        &cancel_lbl,
        can_r.x,
        can_r.y,
        can_r.w,
        can_r.h,
        TextStyle {
            font_family: Some(&pal.ui_font),
            monospace: false,
            size: (pal.small_sz * 0.90).max(9.5),
            bold: false,
            color: pal.text_pri,
            align: TextAlign::Center,
        },
    );
    hit_zones.push((can_r, ViewHit::CancelCrop));

    let pill_box = clamp_box_to_rect(
        px.floor() as i32 - 2,
        py.floor() as i32 - 2,
        total_w.ceil() as i32 + 4,
        pill_h.ceil() as i32 + 4,
        vp,
    );
    (crop_box, pill_box)
}

fn draw_crop_hint_banner(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    vp: Rect,
) -> Option<DamageBox> {
    let s = pal.s;
    let hint = vexel_i18n::t("view.crop_hint");
    let bw = (480.0 * s).min(vp.w as f32 - 24.0);
    let bh = 28.0 * s;
    let bx = vp.x as f32 + (vp.w as f32 - bw) * 0.5;
    let by = vp.y as f32 + 12.0 * s;
    canvas.fill_rounded_rect(bx, by, bw, bh, pal.r_sm, pal.bar_bg.with_alpha(228));
    canvas.stroke_rounded_rect(bx, by, bw, bh, pal.r_sm, 1.0, pal.accent);
    text.draw_text(
        canvas,
        &hint,
        bx as i32,
        by as i32,
        bw as i32,
        bh as i32,
        TextStyle {
            font_family: Some(&pal.ui_font),
            monospace: false,
            size: (pal.small_sz * 0.95).max(10.0),
            bold: true,
            color: pal.accent,
            align: TextAlign::Center,
        },
    );
    clamp_box_to_rect(
        bx.floor() as i32 - 2,
        by.floor() as i32 - 2,
        bw.ceil() as i32 + 4,
        bh.ceil() as i32 + 4,
        vp,
    )
}

fn draw_info_card(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    vp: Rect,
    img: &DecodedImage,
    exif_tags: &[(String, String)],
) -> Option<DamageBox> {
    let s = pal.s;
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
            format!("{}  ·  {}", img.format_label, format_bytes(img.file.len)),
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
    canvas.fill_rounded_rect(cx, cy, card_w, card_h, 7.0 * s, pal.bar_bg.with_alpha(232));
    canvas.stroke_rounded_rect(cx, cy, card_w, card_h, 7.0 * s, 1.0, pal.border);
    let info_title = vexel_i18n::t("view.info_title");
    text.draw_text(
        canvas,
        &info_title,
        (cx + 12.0 * s) as i32,
        (cy + 8.0 * s) as i32,
        (card_w - 24.0 * s) as i32,
        (20.0 * s) as i32,
        TextStyle {
            font_family: Some(&pal.ui_font),
            monospace: false,
            size: (pal.small_sz * 1.04).max(11.0),
            bold: true,
            color: pal.accent,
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
                font_family: Some(&pal.mono_font),
                monospace: true,
                size: (pal.small_sz * 0.90).max(9.5),
                bold: false,
                color: pal.text_mut,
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
                font_family: Some(&pal.mono_font),
                monospace: true,
                size: (pal.small_sz * 0.90).max(9.5),
                bold: false,
                color: pal.text_pri,
                align: TextAlign::Left,
            },
        );
        ry += row_h;
    }
    clamp_box_to_rect(
        cx.floor() as i32 - 2,
        cy.floor() as i32 - 2,
        card_w.ceil() as i32 + 4,
        card_h.ceil() as i32 + 4,
        vp,
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_toolbar(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    w: i32,
    tb_h: i32,
    current_img: Option<&DecodedImage>,
    index: usize,
    total: usize,
    modified: bool,
    crop_mode: bool,
    show_info: bool,
    slideshow: bool,
    hovered: Option<ViewHit>,
    hit_zones: &mut Vec<(Rect, ViewHit)>,
) {
    let s = pal.s;
    canvas.fill_rect_fast(0, 0, w, tb_h, pal.surface);
    canvas.fill_rect_fast(0, tb_h - pal.line_t, w, pal.line_t, pal.border);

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
        let r = Rect {
            x: lx,
            y: btn_y,
            w: bw,
            h: btn_h,
        };
        let bg_c = if enabled && hovered == Some(hit) {
            pal.hover_bg
        } else {
            pal.bar_bg
        };
        canvas.fill_rounded_rect(
            r.x as f32, r.y as f32, r.w as f32, r.h as f32, pal.r_sm, bg_c,
        );
        canvas.stroke_rounded_rect(
            r.x as f32,
            r.y as f32,
            r.w as f32,
            r.h as f32,
            pal.r_sm,
            pal.line_t as f32,
            pal.border,
        );
        text.draw_text(
            canvas,
            lbl,
            r.x,
            r.y,
            r.w,
            r.h,
            TextStyle {
                font_family: Some(&pal.ui_font),
                monospace: false,
                size: pal.ui_sz,
                bold: true,
                color: if enabled { pal.text_pri } else { pal.text_mut },
                align: TextAlign::Center,
            },
        );
        if enabled {
            hit_zones.push((r, hit));
        }
        lx += bw + gap;
    }

    let counter_txt = if total > 0 {
        format!("{} / {}", index + 1, total)
    } else {
        "0 / 0".to_string()
    };
    let counter_style = TextStyle {
        font_family: Some(&pal.mono_font),
        monospace: true,
        size: pal.small_sz,
        bold: true,
        color: pal.text_sec,
        align: TextAlign::Center,
    };
    let counter_w = (text.measure_width(&counter_txt, counter_style).ceil() as i32
        + (14.0 * s) as i32)
        .max((48.0 * s).round() as i32);
    text.draw_text(
        canvas,
        &counter_txt,
        lx,
        btn_y,
        counter_w,
        btn_h,
        counter_style,
    );
    lx += counter_w + gap;

    // Right-side Edit + Zoom + Save Buttons (drawn right-to-left)
    let mut rx = w - (8.0 * s).round() as i32;
    let mut push_btn = |rx: &mut i32,
                        label: &str,
                        hit: ViewHit,
                        highlight: bool,
                        accent_fill: bool,
                        enabled: bool| {
        let st = TextStyle {
            font_family: Some(&pal.ui_font),
            monospace: false,
            size: pal.small_sz,
            // Measure bold whatever the state, so toggling highlight does not
            // change the width and shift the buttons to the left.
            bold: true,
            color: pal.text_pri,
            align: TextAlign::Center,
        };
        let tw = text.measure_width(label, st).ceil() as i32;
        let bw = (tw + (14.0 * s).round() as i32).max((34.0 * s).round() as i32);
        *rx -= bw;
        let r = Rect {
            x: *rx,
            y: btn_y,
            w: bw,
            h: btn_h,
        };
        let hov = enabled && hovered == Some(hit);
        let fill = if accent_fill && enabled {
            if hov {
                pal.accent.with_alpha(230)
            } else {
                pal.accent
            }
        } else if hov {
            pal.hover_bg
        } else {
            pal.bar_bg
        };
        canvas.fill_rounded_rect(
            r.x as f32, r.y as f32, r.w as f32, r.h as f32, pal.r_sm, fill,
        );
        if !accent_fill {
            canvas.stroke_rounded_rect(
                r.x as f32,
                r.y as f32,
                r.w as f32,
                r.h as f32,
                pal.r_sm,
                pal.line_t as f32,
                if highlight { pal.warn_col } else { pal.border },
            );
        }
        let fg = if !enabled {
            pal.text_mut
        } else if accent_fill {
            pal.accent_txt
        } else if highlight {
            pal.warn_col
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
                bold: highlight || accent_fill,
                color: fg,
                align: TextAlign::Center,
            },
        );
        if enabled {
            hit_zones.push((r, hit));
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
    // Always laid out (disabled until there is an edit): showing it only when
    // modified shifted every button to its left, so a click aimed at "1:1"
    // right after an edit hit "Reset" and threw the edit away.
    push_btn(
        &mut rx,
        &reset_lbl,
        ViewHit::ResetEdits,
        modified,
        false,
        has_img && modified,
    );
    rx -= (4.0 * s).round() as i32;
    push_btn(&mut rx, "1:1", ViewHit::Zoom100, false, false, has_img);
    push_btn(&mut rx, &fit_lbl, ViewHit::Fit, false, false, has_img);
    rx -= (4.0 * s).round() as i32;
    push_btn(
        &mut rx,
        &slide_lbl,
        ViewHit::ToggleSlideshow,
        slideshow,
        false,
        total > 1,
    );
    push_btn(
        &mut rx,
        &info_lbl,
        ViewHit::ToggleInfo,
        show_info,
        false,
        has_img,
    );
    push_btn(
        &mut rx,
        &crop_lbl,
        ViewHit::ToggleCrop,
        crop_mode,
        false,
        has_img,
    );
    rx -= (4.0 * s).round() as i32;
    // Draw FlipV, FlipH, RotateRight and RotateLeft with native vector glyphs instead of
    // Unicode `⇅`/`⇄`/`↻`/`↺` so cosmic-text never falls back to system Noto fonts.
    let mut push_icon_btn =
        |rx: &mut i32,
         text_suffix: Option<&str>,
         hit: ViewHit,
         enabled: bool,
         draw_icon: fn(&mut Canvas, f32, f32, f32, Color)| {
            let icon_box = (16.0 * s).round() as i32;
            let suffix_w = text_suffix
                .map(|lbl| {
                    text.measure_width(
                        lbl,
                        TextStyle {
                            font_family: Some(&pal.ui_font),
                            monospace: false,
                            size: pal.small_sz,
                            bold: true,
                            color: pal.text_pri,
                            align: TextAlign::Left,
                        },
                    )
                    .ceil() as i32
                        + (4.0 * s).round() as i32
                })
                .unwrap_or(0);
            let bw =
                (icon_box + suffix_w + (14.0 * s).round() as i32).max((34.0 * s).round() as i32);
            *rx -= bw;
            let r = Rect {
                x: *rx,
                y: btn_y,
                w: bw,
                h: btn_h,
            };
            let hov = enabled && hovered == Some(hit);
            let fill = if hov { pal.hover_bg } else { pal.bar_bg };
            canvas.fill_rounded_rect(
                r.x as f32, r.y as f32, r.w as f32, r.h as f32, pal.r_sm, fill,
            );
            canvas.stroke_rounded_rect(
                r.x as f32,
                r.y as f32,
                r.w as f32,
                r.h as f32,
                pal.r_sm,
                pal.line_t as f32,
                pal.border,
            );
            let fg = if enabled { pal.text_pri } else { pal.text_mut };
            let content_w = icon_box + suffix_w;
            let start_x = r.x as f32 + (r.w - content_w) as f32 * 0.5;
            let icx = start_x + icon_box as f32 * 0.5;
            let icy = r.y as f32 + r.h as f32 * 0.5;
            draw_icon(canvas, icx, icy, s, fg);
            if let Some(lbl) = text_suffix {
                let tx = (start_x + icon_box as f32 + (3.0 * s)).round() as i32;
                text.draw_text(
                    canvas,
                    lbl,
                    tx,
                    r.y,
                    (r.x + r.w - tx).max(1),
                    r.h,
                    TextStyle {
                        font_family: Some(&pal.ui_font),
                        monospace: false,
                        size: pal.small_sz,
                        bold: false,
                        color: fg,
                        align: TextAlign::Left,
                    },
                );
            }
            if enabled {
                hit_zones.push((r, hit));
            }
            *rx -= gap;
        };

    fn draw_flip_v(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let sw = (1.5 * s).max(1.2);
        let h = 5.2 * s;
        let ah = 2.6 * s;
        canvas.draw_line_aa(cx, cy - h, cx, cy + h, sw, col);
        canvas.draw_polyline_aa(
            &[(cx - ah, cy - h + ah), (cx, cy - h), (cx + ah, cy - h + ah)],
            sw,
            col,
        );
        canvas.draw_polyline_aa(
            &[(cx - ah, cy + h - ah), (cx, cy + h), (cx + ah, cy + h - ah)],
            sw,
            col,
        );
    }

    fn draw_flip_h(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let sw = (1.5 * s).max(1.2);
        let w = 5.2 * s;
        let ah = 2.6 * s;
        canvas.draw_line_aa(cx - w, cy, cx + w, cy, sw, col);
        canvas.draw_polyline_aa(
            &[(cx - w + ah, cy - ah), (cx - w, cy), (cx - w + ah, cy + ah)],
            sw,
            col,
        );
        canvas.draw_polyline_aa(
            &[(cx + w - ah, cy - ah), (cx + w, cy), (cx + w - ah, cy + ah)],
            sw,
            col,
        );
    }

    fn draw_rotate_cw(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let sw = (1.5 * s).max(1.2);
        let r = 4.6 * s;
        let mut pts = Vec::with_capacity(14);
        // 270 deg arc ending at top-right (-45 deg)
        for i in 0..=12 {
            let a = std::f32::consts::FRAC_PI_4 + (i as f32 / 12.0) * (1.5 * std::f32::consts::PI);
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
        canvas.draw_polyline_aa(&pts, sw, col);
        if let Some(&(ex, ey)) = pts.last() {
            let ah = 2.6 * s;
            canvas.draw_polyline_aa(
                &[(ex - ah, ey - 0.5 * s), (ex, ey), (ex + 0.5 * s, ey - ah)],
                sw,
                col,
            );
        }
    }

    fn draw_rotate_ccw(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, col: Color) {
        let sw = (1.5 * s).max(1.2);
        let r = 4.6 * s;
        let mut pts = Vec::with_capacity(14);
        // 270 deg CCW arc ending at top-left (-135 deg)
        for i in 0..=12 {
            let a = 3.0 * std::f32::consts::FRAC_PI_4
                - (i as f32 / 12.0) * (1.5 * std::f32::consts::PI);
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
        canvas.draw_polyline_aa(&pts, sw, col);
        if let Some(&(ex, ey)) = pts.last() {
            let ah = 2.6 * s;
            canvas.draw_polyline_aa(
                &[(ex + ah, ey - 0.5 * s), (ex, ey), (ex - 0.5 * s, ey - ah)],
                sw,
                col,
            );
        }
    }

    push_icon_btn(&mut rx, None, ViewHit::FlipV, has_img, draw_flip_v);
    push_icon_btn(&mut rx, None, ViewHit::FlipH, has_img, draw_flip_h);
    push_icon_btn(
        &mut rx,
        Some("90°"),
        ViewHit::RotateRight,
        has_img,
        draw_rotate_cw,
    );
    push_icon_btn(
        &mut rx,
        Some("90°"),
        ViewHit::RotateLeft,
        has_img,
        draw_rotate_ccw,
    );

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
                font_family: Some(&pal.ui_font),
                monospace: false,
                size: pal.ui_sz * 0.94,
                bold: true,
                color: if modified { pal.warn_col } else { pal.text_pri },
                align: TextAlign::Left,
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_statusbar(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    pal: &Palette,
    w: i32,
    h: i32,
    sb_h: i32,
    current_img: Option<&DecodedImage>,
    zoom: f64,
    status_msg: &str,
) {
    let s = pal.s;
    let sb_y = h - sb_h;
    canvas.fill_rect_fast(0, sb_y, w, sb_h, pal.bar_bg);
    canvas.fill_rect_fast(0, sb_y, w, pal.line_t, pal.border);

    let left_info = if !status_msg.is_empty() {
        status_msg.to_string()
    } else if let Some(img) = current_img {
        let zoom_pct = (zoom * 100.0).round() as u32;
        format!(
            "{} × {} px  ·  {}  ·  {}  ·  Zoom {}%",
            img.width,
            img.height,
            img.format_label,
            format_bytes(img.file.len),
            zoom_pct
        )
    } else {
        "VEXEL View".to_string()
    };

    let right_hint = vexel_i18n::t("ux.view_status_keys");
    let rw = (w as f32 * 0.56).round() as i32;
    text.draw_text_ellipsized(
        canvas,
        &left_info,
        (10.0 * s).round() as i32,
        sb_y,
        (w - rw - (20.0 * s).round() as i32).max(120),
        sb_h,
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
        &right_hint,
        w - rw - (10.0 * s).round() as i32,
        sb_y,
        rw,
        sb_h,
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

fn format_bytes(b: u64) -> String {
    if b >= 1024 * 1024 {
        format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KiB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_theme() -> Theme {
        toml::from_str(include_str!("../../../themes/catppuccin-frappe.toml")).expect("valid theme")
    }

    fn test_image(w: u32, h: u32) -> DecodedImage {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [200, 120, 60, 255];
        }
        crate::loader::test_image("photo.png", w, h, rgba)
    }

    #[test]
    fn crop_drag_uses_partial_damage_without_ghosting_and_preserves_hits() {
        vexel_i18n::init();
        let theme = test_theme();
        let img = test_image(400, 300);
        let mut text = TextEngine::new();
        let mut renderer = ViewRenderer::new();
        let mut canvas = Canvas::new(1000, 700).expect("canvas");

        // Frame 1: enter crop mode with initial rect -> Full damage (base built & copied)
        let d1 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            2,
            false,
            1.0,
            100.0,
            100.0,
            true,
            Some((20.0, 20.0, 120.0, 120.0)),
            false,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        assert_eq!(d1, RenderDamage::Full);

        // Frame 2: drag crop rect to a new area -> Partial damage only!
        let d2 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            2,
            false,
            1.0,
            100.0,
            100.0,
            true,
            Some((200.0, 140.0, 340.0, 260.0)),
            false,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        match d2 {
            RenderDamage::Partial(rects) => {
                assert!(!rects.is_empty(), "expected dirty rects on crop drag");
                let vp = renderer.viewport_phys;
                for (rx, ry, rw, rh) in rects {
                    assert!(rx >= vp.x && ry >= vp.y);
                    assert!(rx + rw <= vp.x + vp.w && ry + rh <= vp.y + vp.h);
                }
            }
            RenderDamage::Full => panic!("expected Partial damage on subsequent crop drag"),
        }

        // Toolbar hit zones and floating Apply/Cancel hit zones must both remain intact
        assert!(renderer
            .hit_zones
            .iter()
            .any(|(_, h)| *h == ViewHit::ToggleCrop));
        assert!(renderer
            .hit_zones
            .iter()
            .any(|(_, h)| *h == ViewHit::ApplyCrop));
        assert!(renderer
            .hit_zones
            .iter()
            .any(|(_, h)| *h == ViewHit::CancelCrop));

        // Pixel inside old crop box (img 50,50 -> screen 150, vp.y + 150) must now be dimmed
        let vp = renderer.viewport_phys;
        let old_x = (vp.x + 150) as usize;
        let old_y = (vp.y + 150) as usize;
        let old_off = (old_y * 1000 + old_x) * 4;
        let old_r = canvas.as_rgba_bytes()[old_off];
        assert!(
            old_r < 140,
            "old crop area should be restored to dimmed base, got r={old_r}"
        );

        // Pixel inside new crop box (img 250,200 -> screen 350, vp.y + 300) must be bright (200)
        let new_x = (vp.x + 350) as usize;
        let new_y = (vp.y + 300) as usize;
        let new_off = (new_y * 1000 + new_x) * 4;
        let new_r = canvas.as_rgba_bytes()[new_off];
        assert_eq!(new_r, 200, "new crop area should reveal bright base image");

        // Frame 3: exit crop mode -> Full damage & cache cleared
        let d3 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            2,
            false,
            1.0,
            100.0,
            100.0,
            false,
            None,
            false,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        assert_eq!(d3, RenderDamage::Full);
        assert!(renderer.base_bright.is_none());
        assert!(renderer.base_dimmed.is_none());
        assert_eq!(canvas.as_rgba_bytes()[old_off], 200);
    }

    #[test]
    fn crop_hint_to_selection_and_info_card_transitions_cleanly() {
        vexel_i18n::init();
        let theme = test_theme();
        let img = test_image(400, 300);
        let mut text = TextEngine::new();
        let mut renderer = ViewRenderer::new();
        let mut canvas = Canvas::new(1000, 700).expect("canvas");

        // Enter crop mode with no selection yet -> bright base + hint banner
        let d0 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            1,
            false,
            1.0,
            100.0,
            100.0,
            true,
            None,
            true,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        assert_eq!(d0, RenderDamage::Full);

        // Start dragging selection -> switches to dimmed base (single Full copy), info card on top
        let d1 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            1,
            false,
            1.0,
            100.0,
            100.0,
            true,
            Some((150.0, 100.0, 300.0, 220.0)),
            true,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        assert_eq!(d1, RenderDamage::Full);

        // Hover ApplyCrop button -> Partial damage without rebuilding viewport/toolbar
        renderer.hovered = Some(ViewHit::ApplyCrop);
        let d2 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            1,
            false,
            1.0,
            100.0,
            100.0,
            true,
            Some((150.0, 100.0, 300.0, 220.0)),
            true,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        assert!(matches!(d2, RenderDamage::Partial(_)));

        // Toggle info card off -> Partial damage (restores info box cleanly without full re-blit)
        let d3 = renderer.render(
            &mut canvas,
            &mut text,
            &theme,
            Some(&img),
            1,
            1,
            None,
            false,
            0,
            1,
            false,
            1.0,
            100.0,
            100.0,
            true,
            Some((150.0, 100.0, 300.0, 220.0)),
            false,
            &[],
            false,
            None,
            "photo.png",
            "",
            2.0,
        );
        assert!(matches!(d3, RenderDamage::Partial(_)));
        assert!(renderer.prev_info_box.is_none());
    }
}
