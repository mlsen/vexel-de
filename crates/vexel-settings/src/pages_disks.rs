//! Disks page: the "Formatieren…" / "Abbild schreiben…" forms, the confirmation dialog and
//! the progress card. The UDisks2 work itself lives in `disks.rs`.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use vexel_protocol::sys::tools::{format_bytes_human, DiskDevice, DisksSnapshot};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::disks::{check_image_size, validate_label, DiskOp, DiskTarget, FsKind};
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

/// The form open on the Disks page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DiskForm {
    #[default]
    None,
    /// `part: None` formats the whole disk (new GPT with one partition).
    Format {
        disk: String,
        part: Option<String>,
    },
    Write {
        disk: String,
    },
}

impl DiskForm {
    pub fn disk(&self) -> Option<&str> {
        match self {
            DiskForm::None => None,
            DiskForm::Format { disk, .. } | DiskForm::Write { disk } => Some(disk),
        }
    }
}

/// A running format / image write.
#[derive(Debug, Clone, Default)]
pub struct DiskJob {
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub cancellable: bool,
    pub cancel: Arc<AtomicBool>,
    pub cancelling: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DiskDialog {
    pub form: DiskForm,
    pub fs: FsKind,
    pub label: String,
    pub label_focused: bool,
    pub erase: bool,
    /// Chosen image and its size.
    pub image: Option<(PathBuf, u64)>,
    pub picking: bool,
    /// The "all data will be lost" dialog is open.
    pub confirm: bool,
    /// Keyboard focus in that dialog is on the destructive button (never initially).
    pub confirm_on_danger: bool,
    pub error: Option<String>,
    pub job: Option<DiskJob>,
}

/// Whether the page offers Format / Write for `dev` at all.
pub fn actions_allowed(dev: &DiskDevice) -> bool {
    !dev.system && !dev.read_only && dev.size_bytes > 0
}

/// Partitions get their own "Formatieren…" (not extended-partition stubs, not a file
/// system straight on the disk: that is the disk's own button).
pub fn part_formattable(dev: &DiskDevice, part_path: &str) -> bool {
    dev.partitions
        .iter()
        .any(|p| p.path == part_path && p.path != dev.path && p.size_bytes >= 1024 * 1024)
}

impl DiskDialog {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn open(
        &mut self,
        form: DiskForm,
        dev: &DiskDevice,
        supported: &[(FsKind, Option<String>)],
    ) {
        let busy = self.job.take();
        *self = Self::default();
        self.job = busy;
        self.fs = FsKind::default_for(dev);
        if supported
            .iter()
            .any(|(f, missing)| *f == self.fs && missing.is_some())
        {
            if let Some((f, _)) = supported.iter().find(|(_, m)| m.is_none()) {
                self.fs = *f;
            }
        }
        // Keep the current name if the chosen file system can store it.
        let current = match &form {
            DiskForm::Format { part: Some(p), .. } => dev.partitions.iter().find(|x| &x.path == p),
            _ => dev.partitions.first(),
        }
        .map(|p| p.label.clone())
        .unwrap_or_default();
        if validate_label(self.fs, &current).is_ok() {
            self.label = current;
        }
        self.form = form;
    }

    pub fn close(&mut self) {
        let busy = self.job.take();
        *self = Self::default();
        self.job = busy;
    }

    /// The disk the open form is about, as listed now.
    pub fn device<'a>(&self, snap: &'a DisksSnapshot) -> Option<&'a DiskDevice> {
        let disk = self.form.disk()?;
        snap.devices.iter().find(|d| d.path == disk)
    }

    /// Validates the open form and turns it into the operation to run.
    pub fn build_op(&self, snap: &DisksSnapshot) -> Result<DiskOp, String> {
        let dev = self.device(snap).ok_or_else(|| {
            vexel_i18n::tf(
                "settings.disks.err_gone",
                &[("dev", self.form.disk().unwrap_or("?"))],
            )
        })?;
        if !actions_allowed(dev) {
            return Err(vexel_i18n::tf(
                "settings.disks.err_system",
                &[("dev", &dev.path)],
            ));
        }
        match &self.form {
            DiskForm::None => Err(String::new()),
            DiskForm::Format { part, .. } => {
                if let Some(p) = part {
                    if !part_formattable(dev, p) {
                        return Err(vexel_i18n::tf("settings.disks.err_gone", &[("dev", p)]));
                    }
                }
                validate_label(self.fs, &self.label)?;
                Ok(DiskOp::Format {
                    target: DiskTarget::of(dev, part.clone()),
                    fs: self.fs,
                    label: self.label.clone(),
                    erase: self.erase,
                })
            }
            DiskForm::Write { .. } => {
                let (image, size) = self
                    .image
                    .clone()
                    .ok_or_else(|| vexel_i18n::t("settings.disks.err_no_image"))?;
                check_image_size(size, dev.size_bytes)?;
                Ok(DiskOp::WriteImage {
                    target: DiskTarget::of(dev, None),
                    image,
                })
            }
        }
    }
}

/// "SanDisk Ultra" or the device path when lsblk has no model.
pub fn disk_title(dev: &DiskDevice) -> &str {
    if dev.model.is_empty() {
        &dev.path
    } else {
        &dev.model
    }
}

/// Theme colours the page passes around.
#[derive(Clone, Copy)]
pub(crate) struct Pal {
    pub bg: Color,
    pub surface: Color,
    pub border: Color,
    pub accent: Color,
    pub accent_txt: Color,
    pub text: Color,
    pub text_sec: Color,
    pub muted: Color,
    pub ok: Color,
    pub err: Color,
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn disk_btn(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        st: &UiState<'_>,
        p: &Pal,
        (bx, by, bw, bh): (f32, f32, f32, f32),
        label: &str,
        style: ActionBtnStyle,
        hit: SettingsHit,
    ) {
        let hovered = st.hovered == Some(&hit);
        self.draw_action_btn(
            canvas,
            text,
            s,
            bx,
            by,
            bw,
            bh,
            label,
            style,
            hovered,
            hit,
            p.bg,
            p.surface,
            p.border,
            p.accent,
            p.accent_txt,
            p.text,
            p.text_sec,
            p.muted,
            p.ok,
            p.err,
            Some(st.theme.typography.ui_font.as_str()),
        );
    }

    /// The open form (or the progress of the running job) for `dev`; returns the `y` below.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn disk_form_card(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        st: &UiState<'_>,
        p: &Pal,
        dev: &DiskDevice,
    ) -> f32 {
        let dlg = &st.tools.disk_dlg;
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let pad = 14.0 * s;
        let fx = x + pad;
        let fw = w - pad * 2.0;
        let start = y + 6.0 * s;
        let small = |c: Color| TextStyle {
            font_family: ui_font,
            size: 11.0 * s,
            color: c,
            align: TextAlign::Left,
            ..Default::default()
        };

        // Running job: phase, progress bar, Cancel.
        if let Some(job) = &dlg.job {
            let has_bar = job.total > 0;
            let card_h = pad + 22.0 * s + if has_bar { 40.0 * s } else { 0.0 } + 34.0 * s + pad;
            canvas.fill_rounded_rect(x, start, w, card_h, 8.0 * s, p.surface);
            canvas.stroke_rounded_rect(x, start, w, card_h, 8.0 * s, 1.0, p.border);
            let mut cy = start + pad;
            text.draw_text_ellipsized(
                canvas,
                &job.phase,
                fx as i32,
                cy as i32,
                fw as i32,
                (20.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    bold: true,
                    color: p.text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += 22.0 * s;
            if has_bar {
                let frac = (job.done as f64 / job.total as f64).clamp(0.0, 1.0) as f32;
                canvas.fill_rounded_rect(
                    fx,
                    cy + 6.0 * s,
                    fw,
                    6.0 * s,
                    3.0 * s,
                    p.border.with_alpha(140),
                );
                canvas.fill_rounded_rect(
                    fx,
                    cy + 6.0 * s,
                    (fw * frac).max(6.0 * s),
                    6.0 * s,
                    3.0 * s,
                    p.accent,
                );
                let info = format!(
                    "{} / {}  ({:.0} %)",
                    format_bytes_human(job.done),
                    format_bytes_human(job.total),
                    frac * 100.0
                );
                text.draw_text(
                    canvas,
                    &info,
                    fx as i32,
                    (cy + 16.0 * s) as i32,
                    fw as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        color: p.muted,
                        align: TextAlign::Left,
                        bold: false,
                    },
                );
                cy += 40.0 * s;
            }
            if job.cancelling {
                text.draw_text(
                    canvas,
                    &vexel_i18n::t("settings.disks.cancelling"),
                    fx as i32,
                    (cy + 4.0 * s) as i32,
                    fw as i32,
                    (26.0 * s) as i32,
                    small(p.muted),
                );
            } else if job.cancellable {
                self.disk_btn(
                    canvas,
                    text,
                    s,
                    st,
                    p,
                    (fx, cy + 4.0 * s, 120.0 * s, 26.0 * s),
                    &vexel_i18n::t("settings.disks.cancel"),
                    ActionBtnStyle::Secondary,
                    SettingsHit::DiskJobCancel,
                );
            } else {
                text.draw_text(
                    canvas,
                    &vexel_i18n::t("settings.disks.wait_hint"),
                    fx as i32,
                    (cy + 4.0 * s) as i32,
                    fw as i32,
                    (26.0 * s) as i32,
                    small(p.muted),
                );
            }
            return start + card_h + 10.0 * s;
        }

        let is_write = matches!(dlg.form, DiskForm::Write { .. });
        let whole_disk = matches!(dlg.form, DiskForm::Format { part: None, .. });
        let fs_list: Vec<(FsKind, Option<String>)> = if st.tools.fs_support.is_empty() {
            FsKind::ALL.iter().map(|&f| (f, None)).collect()
        } else {
            st.tools
                .fs_support
                .iter()
                // NTFS only when mkfs.ntfs is there; the others show what is missing.
                .filter(|(f, missing)| *f != FsKind::Ntfs || missing.is_none())
                .cloned()
                .collect()
        };
        let per_row = if fw >= 560.0 * s {
            fs_list.len().max(1)
        } else {
            2
        };
        let card_rows = fs_list.len().div_ceil(per_row) as f32;
        let radio_h = 52.0 * s;
        let gap = 8.0 * s;

        let title_h = 26.0 * s;
        let err_h = if dlg.error.is_some() { 24.0 * s } else { 0.0 };
        let body_h = if is_write {
            22.0 * s + 34.0 * s + 22.0 * s
        } else {
            20.0 * s + card_rows * (radio_h + gap) + 6.0 * s // file system
                + 42.0 * s // name
                + 54.0 * s // erase switch
                + if whole_disk { 22.0 * s } else { 0.0 }
        };
        let card_h = pad + title_h + body_h + err_h + 8.0 * s + 26.0 * s + pad;
        canvas.fill_rounded_rect(x, start, w, card_h, 8.0 * s, p.surface);
        canvas.stroke_rounded_rect(x, start, w, card_h, 8.0 * s, 1.0, p.border);

        let mut cy = start + pad;
        let title = match &dlg.form {
            DiskForm::Format {
                part: Some(part), ..
            } => vexel_i18n::tf("settings.disks.form_format_part", &[("dev", part)]),
            DiskForm::Format { .. } => vexel_i18n::tf(
                "settings.disks.form_format_disk",
                &[("disk", disk_title(dev)), ("dev", &dev.path)],
            ),
            DiskForm::Write { .. } => vexel_i18n::tf(
                "settings.disks.form_write",
                &[("disk", disk_title(dev)), ("dev", &dev.path)],
            ),
            DiskForm::None => return y,
        };
        text.draw_text_ellipsized(
            canvas,
            &title,
            fx as i32,
            cy as i32,
            fw as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: p.text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += title_h;

        if is_write {
            let (name, size) = match &dlg.image {
                Some((path, size)) => (
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    format_bytes_human(*size),
                ),
                None => (vexel_i18n::t("settings.disks.no_image"), String::new()),
            };
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.disks.f_image"),
                fx as i32,
                cy as i32,
                fw as i32,
                (20.0 * s) as i32,
                small(p.muted),
            );
            cy += 22.0 * s;
            let btn_w = 140.0 * s;
            let line = if size.is_empty() {
                name
            } else {
                format!("{name}  ·  {size}")
            };
            text.draw_text_ellipsized(
                canvas,
                &line,
                fx as i32,
                cy as i32,
                (fw - btn_w - 12.0 * s).max(60.0 * s) as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    bold: dlg.image.is_some(),
                    color: if dlg.image.is_some() { p.text } else { p.muted },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.disk_btn(
                canvas,
                text,
                s,
                st,
                p,
                (fx + fw - btn_w, cy, btn_w, 26.0 * s),
                &vexel_i18n::t(if dlg.picking {
                    "settings.disks.picking"
                } else {
                    "settings.disks.pick"
                }),
                ActionBtnStyle::Secondary,
                SettingsHit::DiskPickImage,
            );
            cy += 34.0 * s;
            text.draw_text_ellipsized(
                canvas,
                &vexel_i18n::t("settings.disks.image_hint"),
                fx as i32,
                cy as i32,
                fw as i32,
                (18.0 * s) as i32,
                small(p.muted),
            );
            cy += 22.0 * s;
        } else {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.disks.f_fs"),
                fx as i32,
                cy as i32,
                fw as i32,
                (18.0 * s) as i32,
                small(p.muted),
            );
            cy += 20.0 * s;
            let cw = (fw - gap * (per_row as f32 - 1.0)) / per_row as f32;
            for (i, (fs, missing)) in fs_list.iter().enumerate() {
                let col = (i % per_row) as f32;
                let row = (i / per_row) as f32;
                let rx = fx + col * (cw + gap);
                let ry = cy + row * (radio_h + gap);
                let sub = match missing {
                    Some(tool) => vexel_i18n::tf("settings.disks.fs_missing", &[("tool", tool)]),
                    None => vexel_i18n::t(fs.desc_key()),
                };
                let hit = SettingsHit::DiskSetFs(*fs);
                let hovered = st.hovered == Some(&hit);
                self.draw_radio_card(
                    canvas,
                    text,
                    s,
                    rx,
                    ry,
                    cw,
                    radio_h,
                    fs.name(),
                    &sub,
                    dlg.fs == *fs,
                    hovered && missing.is_none(),
                    hit,
                    p.surface,
                    p.border,
                    p.accent,
                    if missing.is_some() { p.muted } else { p.text },
                    p.muted,
                    ui_font,
                );
            }
            cy += card_rows * (radio_h + gap) + 6.0 * s;

            let label_w = (110.0 * s).min(fw * 0.3);
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.disks.f_label"),
                fx as i32,
                cy as i32,
                label_w as i32,
                (30.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: p.text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let focused = dlg.label_focused;
            let display = if focused {
                format!("{}▏", dlg.label)
            } else {
                dlg.label.clone()
            };
            let placeholder = dlg.label.is_empty() && !focused;
            let field_w = (fw - label_w).min(300.0 * s);
            self.draw_inline_field(
                canvas,
                text,
                s,
                fx + label_w,
                cy,
                field_w,
                30.0 * s,
                if placeholder { "…" } else { &display },
                placeholder,
                focused,
                p.bg,
                p.border,
                p.accent,
                p.text,
                p.muted,
                ui_font,
                SettingsHit::DiskFocusLabel,
            );
            text.draw_text_ellipsized(
                canvas,
                &vexel_i18n::tf(
                    "settings.disks.label_hint",
                    &[("max", &dlg.fs.max_label().to_string())],
                ),
                (fx + label_w + field_w + 10.0 * s) as i32,
                cy as i32,
                (fw - label_w - field_w - 10.0 * s).max(0.0) as i32,
                (30.0 * s) as i32,
                small(p.muted),
            );
            cy += 42.0 * s;

            cy = self.draw_switch_row(
                canvas,
                text,
                s,
                fx,
                cy - 6.0 * s,
                fw,
                &vexel_i18n::t("settings.disks.f_erase"),
                Some(&vexel_i18n::t("settings.disks.f_erase_desc")),
                dlg.erase,
                SettingsHit::DiskToggleErase,
                st.hovered,
                p.surface,
                p.bg,
                p.border,
                p.accent,
                p.accent_txt,
                p.text,
                p.muted,
                ui_font,
            ) + 6.0 * s;
            if whole_disk {
                text.draw_text_ellipsized(
                    canvas,
                    &vexel_i18n::t("settings.disks.gpt_note"),
                    fx as i32,
                    cy as i32,
                    fw as i32,
                    (18.0 * s) as i32,
                    small(p.muted),
                );
                cy += 22.0 * s;
            }
        }

        if let Some(err) = &dlg.error {
            text.draw_text_ellipsized(
                canvas,
                err,
                fx as i32,
                cy as i32,
                fw as i32,
                (20.0 * s) as i32,
                small(p.err),
            );
            cy += 24.0 * s;
        }
        cy += 8.0 * s;
        let submit = vexel_i18n::t(if is_write {
            "settings.disks.write_btn"
        } else {
            "settings.disks.format_btn"
        });
        self.disk_btn(
            canvas,
            text,
            s,
            st,
            p,
            (fx, cy, 150.0 * s, 26.0 * s),
            &submit,
            ActionBtnStyle::Danger,
            SettingsHit::DiskFormNext,
        );
        self.disk_btn(
            canvas,
            text,
            s,
            st,
            p,
            (fx + 160.0 * s, cy, 110.0 * s, 26.0 * s),
            &vexel_i18n::t("settings.disks.cancel"),
            ActionBtnStyle::Ghost,
            SettingsHit::DiskFormCancel,
        );
        (start + card_h).max(cy + 26.0 * s + pad) + 10.0 * s
    }

    /// The "all data will be lost" dialog over the whole window. Cancel has the keyboard
    /// focus first; Enter activates the focused button, so it never confirms by accident.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_disk_confirm(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        win_w: f32,
        win_h: f32,
        s: f32,
        st: &UiState<'_>,
        p: &Pal,
    ) {
        let dlg = &st.tools.disk_dlg;
        let Some(dev) = dlg.device(&st.tools.disks) else {
            return;
        };
        let ui_font = Some(st.theme.typography.ui_font.as_str());

        // Scrim; swallows clicks and hover for everything underneath.
        canvas.fill_rect(0.0, 0.0, win_w, win_h, Color::rgba(0, 0, 0, 150));
        self.push_overlay_hit(0.0, 0.0, win_w, win_h, SettingsHit::DiskModalScrim);

        let (title_key, danger_key) = match &dlg.form {
            DiskForm::Format { part: Some(_), .. } => (
                "settings.disks.confirm_title_part",
                "settings.disks.confirm_format",
            ),
            DiskForm::Format { .. } => (
                "settings.disks.confirm_title_disk",
                "settings.disks.confirm_format",
            ),
            DiskForm::Write { .. } => (
                "settings.disks.confirm_title_write",
                "settings.disks.confirm_write",
            ),
            DiskForm::None => return,
        };
        let line1 = disk_title(dev).to_string();
        let line2 = match &dlg.form {
            DiskForm::Format {
                part: Some(part), ..
            } => {
                let size = dev
                    .partitions
                    .iter()
                    .find(|x| &x.path == part)
                    .map(|x| x.size_bytes)
                    .unwrap_or(0);
                vexel_i18n::tf(
                    "settings.disks.confirm_part_line",
                    &[
                        ("part", part),
                        ("size", &format_bytes_human(size)),
                        ("dev", &dev.path),
                    ],
                )
            }
            _ => format!("{}  ·  {}", dev.path, format_bytes_human(dev.size_bytes)),
        };
        let mut body = match &dlg.form {
            DiskForm::Write { .. } => vexel_i18n::tf(
                "settings.disks.confirm_write_msg",
                &[(
                    "image",
                    &dlg.image
                        .as_ref()
                        .and_then(|(p, _)| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )],
            ),
            DiskForm::Format { part: Some(_), .. } => {
                vexel_i18n::t("settings.disks.confirm_part_msg")
            }
            _ => vexel_i18n::t("settings.disks.confirm_disk_msg"),
        };
        if dlg.erase && !matches!(dlg.form, DiskForm::Write { .. }) {
            body.push(' ');
            body.push_str(&vexel_i18n::t("settings.disks.confirm_erase_msg"));
        }

        let pad = 20.0 * s;
        let card_w = (440.0 * s).min((win_w - 32.0 * s).max(260.0 * s));
        let body_style = TextStyle {
            font_family: ui_font,
            size: 12.5 * s,
            color: p.text_sec,
            align: TextAlign::Left,
            ..Default::default()
        };
        let body_h = text
            .measure_wrapped_height(&body, (card_w - pad * 2.0) as i32, 1.38, body_style)
            .max((20.0 * s) as i32) as f32;
        let btn_h = 32.0 * s;
        let card_h = pad
            + 26.0 * s
            + 10.0 * s
            + 22.0 * s
            + 22.0 * s
            + 12.0 * s
            + body_h
            + 20.0 * s
            + btn_h
            + pad;
        let cx = ((win_w - card_w) * 0.5).max(0.0);
        let cy = ((win_h - card_h) * 0.5).max(0.0);
        canvas.fill_rounded_rect(
            cx,
            cy + 4.0 * s,
            card_w,
            card_h,
            10.0 * s,
            Color::rgba(0, 0, 0, 120),
        );
        canvas.fill_rounded_rect(cx, cy, card_w, card_h, 10.0 * s, p.surface);
        canvas.stroke_rounded_rect(
            cx,
            cy,
            card_w,
            card_h,
            10.0 * s,
            1.0 * s,
            p.err.with_alpha(160),
        );

        let tw = (card_w - pad * 2.0) as i32;
        let mut ty = cy + pad;
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t(title_key),
            (cx + pad) as i32,
            ty as i32,
            tw,
            (24.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 15.0 * s,
                bold: true,
                color: p.text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        ty += 36.0 * s;
        for (line, mono) in [(&line1, false), (&line2, true)] {
            text.draw_text_ellipsized(
                canvas,
                line,
                (cx + pad) as i32,
                ty as i32,
                tw,
                (20.0 * s) as i32,
                TextStyle {
                    font_family: if mono {
                        Some(st.theme.typography.mono_font.as_str())
                    } else {
                        ui_font
                    },
                    monospace: mono,
                    size: 13.0 * s,
                    bold: true,
                    color: p.text,
                    align: TextAlign::Left,
                },
            );
            ty += 22.0 * s;
        }
        ty += 12.0 * s;
        text.draw_text_wrapped(
            canvas,
            &body,
            (cx + pad) as i32,
            ty as i32,
            tw,
            body_h as i32,
            1.38,
            body_style,
        );

        // Buttons: Cancel (focused first) left of the destructive one.
        let by = cy + card_h - pad - btn_h;
        let danger_w = 150.0 * s;
        let cancel_w = 120.0 * s;
        let dx = cx + card_w - pad - danger_w;
        let kx = dx - 10.0 * s - cancel_w;
        let cancel_hit = SettingsHit::DiskConfirmCancel;
        let danger_hit = SettingsHit::DiskConfirm;
        let cancel_hov = st.hovered == Some(&cancel_hit);
        let danger_hov = st.hovered == Some(&danger_hit);
        canvas.fill_rounded_rect(
            kx,
            by,
            cancel_w,
            btn_h,
            6.0 * s,
            if cancel_hov { p.border } else { p.bg },
        );
        canvas.stroke_rounded_rect(kx, by, cancel_w, btn_h, 6.0 * s, 1.0 * s, p.border);
        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.disks.cancel"),
            kx as i32,
            by as i32,
            cancel_w as i32,
            btn_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                color: p.text,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        canvas.fill_rounded_rect(
            dx,
            by,
            danger_w,
            btn_h,
            6.0 * s,
            if danger_hov {
                p.err
            } else {
                p.err.with_alpha(215)
            },
        );
        text.draw_text(
            canvas,
            &vexel_i18n::t(danger_key),
            dx as i32,
            by as i32,
            danger_w as i32,
            btn_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                bold: true,
                color: Color::WHITE,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        // Keyboard focus ring.
        let (fx, fw) = if dlg.confirm_on_danger {
            (dx, danger_w)
        } else {
            (kx, cancel_w)
        };
        canvas.stroke_rounded_rect(
            fx - 3.0 * s,
            by - 3.0 * s,
            fw + 6.0 * s,
            btn_h + 6.0 * s,
            8.0 * s,
            2.0 * s,
            p.accent,
        );
        self.push_overlay_hit(kx, by, cancel_w, btn_h, cancel_hit);
        self.push_overlay_hit(dx, by, danger_w, btn_h, danger_hit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vexel_protocol::sys::tools::DiskPartition;

    fn stick(system: bool) -> DiskDevice {
        DiskDevice {
            name: "sdb".into(),
            path: "/dev/sdb".into(),
            model: "Ultra".into(),
            size_bytes: 8 << 30,
            removable: true,
            transport: "USB".into(),
            partitions: vec![
                DiskPartition {
                    name: "sdb1".into(),
                    path: "/dev/sdb1".into(),
                    label: "OLD STICK".into(),
                    fstype: "vfat".into(),
                    size_bytes: 8 << 30,
                    fsused_bytes: None,
                    fssize_bytes: None,
                    mountpoint: String::new(),
                    removable: true,
                },
                DiskPartition {
                    name: "sdb2".into(),
                    path: "/dev/sdb2".into(),
                    label: String::new(),
                    fstype: String::new(),
                    size_bytes: 1024,
                    fsused_bytes: None,
                    fssize_bytes: None,
                    mountpoint: String::new(),
                    removable: true,
                },
            ],
            system,
            read_only: false,
        }
    }

    #[test]
    fn system_disks_get_no_actions_and_no_op() {
        let dev = stick(true);
        assert!(!actions_allowed(&dev));
        let snap = DisksSnapshot {
            devices: vec![dev.clone()],
        };
        let mut dlg = DiskDialog::default();
        dlg.open(
            DiskForm::Format {
                disk: dev.path.clone(),
                part: None,
            },
            &dev,
            &[],
        );
        assert!(dlg.build_op(&snap).is_err());
        let mut ro = stick(false);
        ro.read_only = true;
        assert!(!actions_allowed(&ro));
    }

    #[test]
    fn format_form_defaults_and_validation() {
        let dev = stick(false);
        let snap = DisksSnapshot {
            devices: vec![dev.clone()],
        };
        let mut dlg = DiskDialog::default();
        dlg.open(
            DiskForm::Format {
                disk: dev.path.clone(),
                part: None,
            },
            &dev,
            &[],
        );
        assert_eq!(dlg.fs, FsKind::Exfat);
        assert_eq!(dlg.label, "OLD STICK", "current name kept");
        match dlg.build_op(&snap) {
            Ok(DiskOp::Format {
                target, fs, erase, ..
            }) => {
                assert_eq!(target.disk_path, "/dev/sdb");
                assert_eq!(target.part_path, None);
                assert_eq!(fs, FsKind::Exfat);
                assert!(!erase);
            }
            other => panic!("{other:?}"),
        }
        dlg.fs = FsKind::Fat32;
        dlg.label = "VIEL ZU LANGER NAME".into();
        assert!(dlg.build_op(&snap).is_err());
        // Extended-partition stubs (1 KiB) and unknown partitions are not formattable.
        assert!(part_formattable(&dev, "/dev/sdb1"));
        assert!(!part_formattable(&dev, "/dev/sdb2"));
        assert!(!part_formattable(&dev, "/dev/sdc1"));
    }

    #[test]
    fn missing_default_fs_falls_back_to_an_available_one() {
        let dev = stick(false);
        let support = vec![
            (FsKind::Exfat, Some("mkfs.exfat".to_string())),
            (FsKind::Fat32, None),
            (FsKind::Ext4, None),
        ];
        let mut dlg = DiskDialog::default();
        dlg.open(
            DiskForm::Format {
                disk: dev.path.clone(),
                part: None,
            },
            &dev,
            &support,
        );
        assert_eq!(dlg.fs, FsKind::Fat32);
    }

    #[test]
    fn write_form_needs_an_image_that_fits() {
        let dev = stick(false);
        let snap = DisksSnapshot {
            devices: vec![dev.clone()],
        };
        let mut dlg = DiskDialog::default();
        dlg.open(
            DiskForm::Write {
                disk: dev.path.clone(),
            },
            &dev,
            &[],
        );
        assert!(dlg.build_op(&snap).is_err(), "no image yet");
        dlg.image = Some((PathBuf::from("/tmp/big.iso"), (8 << 30) + 1));
        assert!(dlg.build_op(&snap).is_err(), "too big");
        dlg.image = Some((PathBuf::from("/tmp/ok.iso"), 2 << 30));
        assert!(matches!(dlg.build_op(&snap), Ok(DiskOp::WriteImage { .. })));
    }
}
