//! Generic modal dialog used by the newer vexel-files dialogs (conflicts, properties,
//! "open with", batch rename, empty trash, quick preview, drives, ...).
//!
//! A dialog is described per frame as a [`DialogView`] (title, rows, buttons) and drawn
//! by [`render_dialog`], which returns the hit zones. Text inputs stay owned by the
//! dialog state and are passed in as a slice, rows refer to them by index.

use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextInput, TextStyle};

use crate::ui::Rect;

/// Height of a list row in logical pixels.
pub const LIST_ROW_PX: f64 = 30.0;

/// What a click inside a dialog hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DlgHit {
    Button(u32),
    Toggle(u32),
    /// `(list id, item index)`
    Item(u32, usize),
    /// Index into the dialog's input slice.
    Input(usize),
    /// Clicked inside the dialog but on nothing interactive.
    Inside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Muted,
    Error,
    Ok,
    Mono,
    Heading,
}

#[derive(Debug, Clone)]
pub struct ListItem {
    pub primary: String,
    pub secondary: String,
    /// Short tag drawn in front of the primary text (e.g. an extension badge).
    pub badge: Option<String>,
    /// Draw the primary text in the error colour (e.g. a rename collision).
    pub warn: bool,
}

impl ListItem {
    pub fn new(primary: impl Into<String>, secondary: impl Into<String>) -> Self {
        Self {
            primary: primary.into(),
            secondary: secondary.into(),
            badge: None,
            warn: false,
        }
    }
}

pub struct DlgImage<'a> {
    pub rgba: &'a [u8],
    pub width: u32,
    pub height: u32,
}

pub enum DlgRow<'a> {
    Text(String, Tone),
    /// Label / value pair (properties style).
    Field(String, String),
    Input {
        label: String,
        slot: usize,
        placeholder: String,
    },
    Toggle {
        id: u32,
        label: String,
        value: bool,
    },
    List {
        id: u32,
        items: Vec<ListItem>,
        selected: Option<usize>,
        scroll: usize,
        rows: usize,
    },
    /// 0.0 ..= 1.0
    Progress(f32),
    Image(DlgImage<'a>, f32),
    /// Monospace text block (preview of a text file), at most `max_lines` lines.
    Code(String, usize),
    /// Row of choice chips; the active one is highlighted.
    Chips {
        id: u32,
        options: Vec<String>,
        active: usize,
    },
    Separator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnKind {
    Normal,
    Primary,
    Danger,
}

pub struct DlgButton {
    pub id: u32,
    pub label: String,
    pub kind: BtnKind,
    pub enabled: bool,
    /// Enter presses it; shown by a ring.
    pub focused: bool,
}

impl DlgButton {
    pub fn new(id: u32, label: impl Into<String>, kind: BtnKind) -> Self {
        Self {
            id,
            label: label.into(),
            kind,
            enabled: true,
            focused: false,
        }
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

pub struct DialogView<'a> {
    pub title: String,
    pub rows: Vec<DlgRow<'a>>,
    pub buttons: Vec<DlgButton>,
    /// Logical width before UI scaling.
    pub width: f32,
}

#[derive(Debug, Clone, Default)]
pub struct DialogLayout {
    pub rect: Option<Rect>,
    pub zones: Vec<(Rect, DlgHit)>,
}

impl DialogLayout {
    /// `px`/`py` are buffer pixels.
    pub fn hit(&self, px: f64, py: f64) -> Option<DlgHit> {
        let rect = self.rect?;
        for (r, hit) in &self.zones {
            if r.contains(px, py) {
                return Some(*hit);
            }
        }
        if rect.contains(px, py) {
            Some(DlgHit::Inside)
        } else {
            None
        }
    }
}

struct Palette {
    bg: Color,
    surface: Color,
    border: Color,
    accent: Color,
    accent_txt: Color,
    text_pri: Color,
    text_sec: Color,
    text_mut: Color,
    err: Color,
    ok: Color,
    hover: Color,
    is_light: bool,
}

impl Palette {
    fn from_theme(theme: &Theme) -> Self {
        let is_light = theme.meta.appearance == Appearance::Light;
        Self {
            bg: Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255)),
            surface: Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255)),
            border: Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255)),
            accent: Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255)),
            accent_txt: Color::from_hex_or(&theme.colors.accent_text, Color::WHITE),
            text_pri: Color::from_hex_or(&theme.colors.text_primary, Color::WHITE),
            text_sec: Color::from_hex_or(
                &theme.colors.text_secondary,
                Color::rgba(154, 163, 181, 255),
            ),
            text_mut: Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255)),
            err: Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255)),
            ok: Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255)),
            hover: if is_light {
                Color::rgba(15, 23, 42, 15)
            } else {
                Color::rgba(255, 255, 255, 16)
            },
            is_light,
        }
    }
}

fn row_height(row: &DlgRow<'_>, s: f32, inner_w: f32) -> f32 {
    match row {
        DlgRow::Text(_, Tone::Heading) => 26.0 * s,
        DlgRow::Text(..) => 22.0 * s,
        DlgRow::Field(..) => 22.0 * s,
        DlgRow::Input { .. } => 54.0 * s,
        DlgRow::Toggle { .. } => 30.0 * s,
        DlgRow::List { rows, .. } => (*rows as f32) * LIST_ROW_PX as f32 * s + 4.0 * s,
        DlgRow::Progress(_) => 18.0 * s,
        DlgRow::Image(img, max_h) => {
            if img.width == 0 || img.height == 0 {
                0.0
            } else {
                let scale = (inner_w / img.width as f32).min(max_h * s / img.height as f32);
                (img.height as f32 * scale.min(2.0 * s)).round() + 8.0 * s
            }
        }
        DlgRow::Code(text, max_lines) => {
            let lines = text.lines().count().clamp(1, *max_lines);
            lines as f32 * 17.0 * s + 14.0 * s
        }
        DlgRow::Chips { .. } => 34.0 * s,
        DlgRow::Separator => 12.0 * s,
    }
}

const TITLE_PX: f32 = 34.0;
const BUTTON_PX: f32 = 30.0;

fn rows_height(view: &DialogView<'_>, s: f32, inner_w: f32) -> f32 {
    view.rows
        .iter()
        .map(|r| row_height(r, s, inner_w) + 4.0 * s)
        .sum()
}

fn footer_height(view: &DialogView<'_>, s: f32) -> f32 {
    if view.buttons.is_empty() {
        8.0 * s
    } else {
        (BUTTON_PX + 26.0) * s
    }
}

/// How tall a dialog gets in a window of `h` pixels.
fn max_height(h: f32, s: f32) -> f32 {
    h - 24.0 * s
}

/// How many rows the list in `view` can have so that the whole dialog fits into a window of
/// `h` pixels. A row that does not fit is not drawn at all, nor is what comes after it.
pub fn fitting_list_rows(view: &DialogView<'_>, h: f32, s: f32) -> usize {
    let listed: usize = view
        .rows
        .iter()
        .map(|r| match r {
            DlgRow::List { rows, .. } => *rows,
            _ => 0,
        })
        .sum();
    let row = LIST_ROW_PX as f32 * s;
    let others = rows_height(view, s, 0.0) - listed as f32 * row;
    let free = max_height(h, s) - (TITLE_PX + 10.0) * s - footer_height(view, s) - others;
    (free / row).max(0.0) as usize
}

fn rect_f(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect {
        x: x.round() as i32,
        y: y.round() as i32,
        w: w.round() as i32,
        h: h.round() as i32,
    }
}

/// Draws `view` centered on the canvas (with a scrim) and returns its hit zones.
#[allow(clippy::too_many_arguments)]
pub fn render_dialog(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    theme: &Theme,
    s: f32,
    view: &DialogView<'_>,
    inputs: &mut [TextInput],
    hovered: Option<DlgHit>,
) -> DialogLayout {
    let pal = Palette::from_theme(theme);
    let w = canvas.width() as f32;
    let h = canvas.height() as f32;
    let ui_font = theme.typography.ui_font.clone();
    let mono_font = theme.typography.mono_font.clone();
    let ui_sz = (theme.typography.base_size * s * 0.94).clamp(11.0, 38.0);
    let small_sz = (theme.typography.base_size * s * 0.80).clamp(10.0, 32.0);
    let mono_sz = (theme.typography.mono_size * s * 0.80).clamp(9.5, 30.0);
    let line_t = (1.0 * s).round().max(1.0);
    let r_sm = (4.0 * s).clamp(3.0, 8.0);

    canvas.fill_rect_fast(
        0,
        0,
        w as i32,
        h as i32,
        Color::rgba(0, 0, 0, if pal.is_light { 70 } else { 135 }),
    );

    let pad = 16.0 * s;
    let dlg_w = (view.width * s).min(w - 24.0 * s).max(260.0_f32.min(w));
    let inner_w = dlg_w - pad * 2.0;
    let title_h = TITLE_PX * s;
    let btn_h = BUTTON_PX * s;
    let rows_h = rows_height(view, s, inner_w);
    let footer_h = footer_height(view, s);
    let dlg_h = (title_h + 10.0 * s + rows_h + footer_h).min(max_height(h, s));
    let dx = ((w - dlg_w) * 0.5).round();
    let dy = ((h - dlg_h) * 0.5).round();
    let mut layout = DialogLayout {
        rect: Some(rect_f(dx, dy, dlg_w, dlg_h)),
        zones: Vec::new(),
    };

    let r_mod = (10.0 * s).clamp(7.0, 16.0);
    canvas.fill_rounded_rect(
        dx - 3.0 * s,
        dy + 6.0 * s,
        dlg_w + 6.0 * s,
        dlg_h + 6.0 * s,
        r_mod + 2.0 * s,
        Color::rgba(0, 0, 0, if pal.is_light { 42 } else { 110 }),
    );
    canvas.fill_rounded_rect(dx, dy, dlg_w, dlg_h, r_mod, pal.surface);
    canvas.stroke_rounded_rect(dx, dy, dlg_w, dlg_h, r_mod, line_t, pal.border);

    let style = |size: f32, bold: bool, color: Color, align: TextAlign, mono: bool| TextStyle {
        font_family: Some(if mono { &mono_font } else { &ui_font }),
        monospace: mono,
        size,
        bold,
        color,
        align,
    };

    text.draw_text_ellipsized(
        canvas,
        &view.title,
        (dx + pad) as i32,
        (dy + 8.0 * s) as i32,
        inner_w as i32,
        (26.0 * s) as i32,
        style(ui_sz * 1.06, true, pal.text_pri, TextAlign::Left, false),
    );

    let content_bottom = dy + dlg_h - footer_h;
    let mut cy = dy + title_h + 6.0 * s;
    let x0 = dx + pad;
    for row in &view.rows {
        let rh = row_height(row, s, inner_w);
        if cy + rh > content_bottom + 1.0 {
            break;
        }
        match row {
            DlgRow::Text(t, tone) => {
                let (color, mono, bold, size) = match tone {
                    Tone::Normal => (pal.text_pri, false, false, small_sz),
                    Tone::Muted => (pal.text_sec, false, false, small_sz * 0.95),
                    Tone::Error => (pal.err, false, true, small_sz),
                    Tone::Ok => (pal.ok, false, true, small_sz),
                    Tone::Mono => (pal.text_sec, true, false, mono_sz),
                    Tone::Heading => (pal.text_mut, true, true, small_sz * 0.86),
                };
                text.draw_text_ellipsized(
                    canvas,
                    t,
                    x0 as i32,
                    cy as i32,
                    inner_w as i32,
                    rh as i32,
                    style(size, bold, color, TextAlign::Left, mono),
                );
            }
            DlgRow::Field(label, value) => {
                let lw = (inner_w * 0.32).round();
                text.draw_text_ellipsized(
                    canvas,
                    label,
                    x0 as i32,
                    cy as i32,
                    (lw - 8.0 * s) as i32,
                    rh as i32,
                    style(small_sz, false, pal.text_sec, TextAlign::Left, false),
                );
                text.draw_text_ellipsized(
                    canvas,
                    value,
                    (x0 + lw) as i32,
                    cy as i32,
                    (inner_w - lw) as i32,
                    rh as i32,
                    style(small_sz, false, pal.text_pri, TextAlign::Left, false),
                );
            }
            DlgRow::Input {
                label,
                slot,
                placeholder,
            } => {
                text.draw_text(
                    canvas,
                    label,
                    x0 as i32,
                    cy as i32,
                    inner_w as i32,
                    (18.0 * s) as i32,
                    style(small_sz * 0.92, false, pal.text_sec, TextAlign::Left, false),
                );
                if let Some(input) = inputs.get_mut(*slot) {
                    let iy = cy + 20.0 * s;
                    let ih = 30.0 * s;
                    input.render(
                        canvas,
                        text,
                        x0,
                        iy,
                        inner_w,
                        ih,
                        s,
                        theme,
                        placeholder,
                        mono_sz,
                        None,
                    );
                    layout
                        .zones
                        .push((rect_f(x0, iy, inner_w, ih), DlgHit::Input(*slot)));
                }
            }
            DlgRow::Toggle { id, label, value } => {
                let hit = DlgHit::Toggle(*id);
                let r = rect_f(x0, cy, inner_w, rh);
                if hovered == Some(hit) {
                    canvas.fill_rounded_rect(x0, cy, inner_w, rh, r_sm, pal.hover);
                }
                let bs = 16.0 * s;
                let bx = x0 + 6.0 * s;
                let by = cy + (rh - bs) * 0.5;
                canvas.fill_rounded_rect(
                    bx,
                    by,
                    bs,
                    bs,
                    3.0 * s,
                    if *value { pal.accent } else { pal.bg },
                );
                canvas.stroke_rounded_rect(
                    bx,
                    by,
                    bs,
                    bs,
                    3.0 * s,
                    line_t,
                    if *value { pal.accent } else { pal.border },
                );
                if *value {
                    text.draw_text(
                        canvas,
                        "✓",
                        bx as i32,
                        by as i32,
                        bs as i32,
                        bs as i32,
                        style(
                            small_sz * 0.9,
                            true,
                            pal.accent_txt,
                            TextAlign::Center,
                            false,
                        ),
                    );
                }
                text.draw_text_ellipsized(
                    canvas,
                    label,
                    (bx + bs + 10.0 * s) as i32,
                    cy as i32,
                    (inner_w - bs - 20.0 * s) as i32,
                    rh as i32,
                    style(small_sz, false, pal.text_pri, TextAlign::Left, false),
                );
                layout.zones.push((r, hit));
            }
            DlgRow::List {
                id,
                items,
                selected,
                scroll,
                rows,
            } => {
                canvas.fill_rounded_rect(x0, cy, inner_w, rh, r_sm, pal.bg);
                canvas.stroke_rounded_rect(x0, cy, inner_w, rh, r_sm, line_t, pal.border);
                let item_h = LIST_ROW_PX as f32 * s;
                let mut iy = cy + 2.0 * s;
                for (idx, item) in items.iter().enumerate().skip(*scroll).take(*rows) {
                    let hit = DlgHit::Item(*id, idx);
                    let ir = rect_f(x0 + 2.0 * s, iy, inner_w - 4.0 * s, item_h);
                    if *selected == Some(idx) {
                        canvas.fill_rounded_rect(
                            x0 + 2.0 * s,
                            iy,
                            inner_w - 4.0 * s,
                            item_h,
                            r_sm,
                            pal.accent.with_alpha(if pal.is_light { 42 } else { 52 }),
                        );
                    } else if hovered == Some(hit) {
                        canvas.fill_rounded_rect(
                            x0 + 2.0 * s,
                            iy,
                            inner_w - 4.0 * s,
                            item_h,
                            r_sm,
                            pal.hover,
                        );
                    }
                    let mut tx = x0 + 10.0 * s;
                    if let Some(badge) = &item.badge {
                        let bw = 34.0 * s;
                        let bh = 18.0 * s;
                        canvas.fill_rounded_rect(
                            tx,
                            iy + (item_h - bh) * 0.5,
                            bw,
                            bh,
                            3.0 * s,
                            pal.accent.with_alpha(40),
                        );
                        text.draw_text(
                            canvas,
                            badge,
                            tx as i32,
                            (iy + (item_h - bh) * 0.5) as i32,
                            bw as i32,
                            bh as i32,
                            style(small_sz * 0.72, true, pal.accent, TextAlign::Center, true),
                        );
                        tx += bw + 8.0 * s;
                    }
                    let sec_w = if item.secondary.is_empty() {
                        0.0
                    } else {
                        (inner_w * 0.45).round()
                    };
                    let prim_w = x0 + inner_w - tx - sec_w - 10.0 * s;
                    text.draw_text_ellipsized(
                        canvas,
                        &item.primary,
                        tx as i32,
                        iy as i32,
                        prim_w.max(20.0) as i32,
                        item_h as i32,
                        style(
                            small_sz,
                            *selected == Some(idx),
                            if item.warn { pal.err } else { pal.text_pri },
                            TextAlign::Left,
                            false,
                        ),
                    );
                    if sec_w > 0.0 {
                        text.draw_text_ellipsized(
                            canvas,
                            &item.secondary,
                            (x0 + inner_w - sec_w - 10.0 * s) as i32,
                            iy as i32,
                            sec_w as i32,
                            item_h as i32,
                            style(
                                small_sz * 0.9,
                                false,
                                if item.warn { pal.err } else { pal.text_sec },
                                TextAlign::Right,
                                false,
                            ),
                        );
                    }
                    layout.zones.push((ir, hit));
                    iy += item_h;
                }
                if items.len() > *rows && *rows > 0 {
                    // Thin scroll indicator.
                    let track_h = rh - 8.0 * s;
                    let thumb_h = (track_h * (*rows as f32 / items.len() as f32)).max(12.0 * s);
                    let max_scroll = (items.len() - rows) as f32;
                    let ty = cy
                        + 4.0 * s
                        + (track_h - thumb_h) * (*scroll as f32 / max_scroll.max(1.0)).min(1.0);
                    canvas.fill_rounded_rect(
                        x0 + inner_w - 5.0 * s,
                        ty,
                        3.0 * s,
                        thumb_h,
                        1.5 * s,
                        pal.text_mut.with_alpha(150),
                    );
                }
            }
            DlgRow::Progress(frac) => {
                let bh = 8.0 * s;
                let by = cy + (rh - bh) * 0.5;
                canvas.fill_rounded_rect(x0, by, inner_w, bh, bh * 0.5, pal.bg);
                let fw = (inner_w * frac.clamp(0.0, 1.0)).max(bh);
                canvas.fill_rounded_rect(x0, by, fw, bh, bh * 0.5, pal.accent);
            }
            DlgRow::Image(img, max_h) => {
                if img.width > 0 && img.height > 0 {
                    let scale = (inner_w / img.width as f32)
                        .min(max_h * s / img.height as f32)
                        .min(2.0 * s);
                    let iw = (img.width as f32 * scale).round();
                    let ih = (img.height as f32 * scale).round();
                    let ix = x0 + (inner_w - iw) * 0.5;
                    canvas.draw_rgba_rounded(
                        img.rgba,
                        img.width,
                        img.height,
                        ix as i32,
                        (cy + 4.0 * s) as i32,
                        iw as i32,
                        ih as i32,
                        6.0 * s,
                    );
                }
            }
            DlgRow::Code(body, max_lines) => {
                canvas.fill_rounded_rect(x0, cy, inner_w, rh, r_sm, pal.bg);
                let lh = 17.0 * s;
                let mut ly = cy + 7.0 * s;
                for line in body.lines().take(*max_lines) {
                    let shown: String = line.replace('\t', "    ").chars().take(400).collect();
                    text.draw_text_ellipsized(
                        canvas,
                        &shown,
                        (x0 + 8.0 * s) as i32,
                        ly as i32,
                        (inner_w - 16.0 * s) as i32,
                        lh as i32,
                        style(mono_sz * 0.92, false, pal.text_sec, TextAlign::Left, true),
                    );
                    ly += lh;
                }
            }
            DlgRow::Chips {
                id,
                options,
                active,
            } => {
                let gap = 6.0 * s;
                let n = options.len().max(1) as f32;
                let cw = (inner_w - gap * (n - 1.0)) / n;
                let ch = 28.0 * s;
                for (i, opt) in options.iter().enumerate() {
                    let cx = x0 + i as f32 * (cw + gap);
                    let hit = DlgHit::Item(*id, i);
                    let on = i == *active;
                    canvas.fill_rounded_rect(
                        cx,
                        cy,
                        cw,
                        ch,
                        r_sm,
                        if on {
                            pal.accent.with_alpha(52)
                        } else if hovered == Some(hit) {
                            pal.hover
                        } else {
                            pal.bg
                        },
                    );
                    canvas.stroke_rounded_rect(
                        cx,
                        cy,
                        cw,
                        ch,
                        r_sm,
                        line_t,
                        if on { pal.accent } else { pal.border },
                    );
                    text.draw_text_ellipsized(
                        canvas,
                        opt,
                        (cx + 4.0 * s) as i32,
                        cy as i32,
                        (cw - 8.0 * s) as i32,
                        ch as i32,
                        style(
                            small_sz * 0.92,
                            on,
                            if on { pal.accent } else { pal.text_sec },
                            TextAlign::Center,
                            false,
                        ),
                    );
                    layout.zones.push((rect_f(cx, cy, cw, ch), hit));
                }
            }
            DlgRow::Separator => {
                canvas.fill_rect_fast(
                    x0 as i32,
                    (cy + rh * 0.5) as i32,
                    inner_w as i32,
                    line_t as i32,
                    pal.border,
                );
            }
        }
        cy += rh + 4.0 * s;
    }

    if !view.buttons.is_empty() {
        let by = dy + dlg_h - btn_h - 14.0 * s;
        let gap = 8.0 * s;
        let mut bx = dx + dlg_w - pad;
        for btn in view.buttons.iter().rev() {
            let lbl_style = style(small_sz, true, pal.text_pri, TextAlign::Center, false);
            let bw = (text.measure_width(&btn.label, lbl_style) + 28.0 * s).max(84.0 * s);
            bx -= bw;
            let hit = DlgHit::Button(btn.id);
            let hov = btn.enabled && hovered == Some(hit);
            let (fill, fg, stroke) = match btn.kind {
                BtnKind::Primary => (
                    if hov {
                        pal.accent.with_alpha(230)
                    } else {
                        pal.accent
                    },
                    pal.accent_txt,
                    pal.accent,
                ),
                BtnKind::Danger => (
                    if hov {
                        pal.err.with_alpha(230)
                    } else {
                        pal.err
                    },
                    Color::WHITE,
                    pal.err,
                ),
                BtnKind::Normal => (
                    if hov { pal.hover } else { pal.bg },
                    pal.text_pri,
                    pal.border,
                ),
            };
            let alpha_mul = if btn.enabled { 255 } else { 110 };
            canvas.fill_rounded_rect(
                bx,
                by,
                bw,
                btn_h,
                r_sm,
                fill.with_alpha(((fill.a as u32 * alpha_mul) / 255) as u8),
            );
            canvas.stroke_rounded_rect(bx, by, bw, btn_h, r_sm, line_t, stroke);
            if btn.focused {
                let r = vexel_ui::UiRect::new(bx, by, bw, btn_h);
                vexel_ui::draw_focus_ring(canvas, r, s, theme);
            }
            text.draw_text(
                canvas,
                &btn.label,
                bx as i32,
                by as i32,
                bw as i32,
                btn_h as i32,
                style(
                    small_sz,
                    true,
                    if btn.enabled { fg } else { fg.with_alpha(140) },
                    TextAlign::Center,
                    false,
                ),
            );
            if btn.enabled {
                layout.zones.push((rect_f(bx, by, bw, btn_h), hit));
            }
            bx -= gap;
        }
    }

    layout
}

/// Keeps `selected` visible in a list of `rows` visible rows.
pub fn clamp_scroll(selected: usize, scroll: usize, rows: usize, len: usize) -> usize {
    if rows == 0 || len == 0 {
        return 0;
    }
    let mut sc = scroll;
    if selected < sc {
        sc = selected;
    } else if selected >= sc + rows {
        sc = selected + 1 - rows;
    }
    sc.min(len.saturating_sub(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_scroll_keeps_selection_visible() {
        assert_eq!(clamp_scroll(0, 5, 4, 20), 0);
        assert_eq!(clamp_scroll(10, 0, 4, 20), 7);
        assert_eq!(clamp_scroll(19, 0, 4, 20), 16);
        assert_eq!(clamp_scroll(3, 2, 4, 3), 0);
    }

    #[test]
    fn layout_hit_prefers_zones_then_inside() {
        let layout = DialogLayout {
            rect: Some(Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 100,
            }),
            zones: vec![(
                Rect {
                    x: 10,
                    y: 10,
                    w: 20,
                    h: 20,
                },
                DlgHit::Button(1),
            )],
        };
        assert_eq!(layout.hit(15.0, 15.0), Some(DlgHit::Button(1)));
        assert_eq!(layout.hit(50.0, 50.0), Some(DlgHit::Inside));
        assert_eq!(layout.hit(150.0, 50.0), None);
    }
}
