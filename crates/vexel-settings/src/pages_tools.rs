use vexel_protocol::sys::tools::{
    format_bytes_human, is_user_mountpoint, DefaultAppSlot, DisksSnapshot, PrintersSnapshot,
};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::{ActionBtnStyle, DropdownId, DropdownItem};
use crate::disks::FsKind;
use crate::pages_disks::{actions_allowed, part_formattable, DiskDialog, DiskForm, Pal};
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct ToolsPageState {
    pub default_apps: Vec<DefaultAppSlot>,
    pub autostart_input: String,
    pub autostart_focused: bool,
    pub printers: PrintersSnapshot,
    pub printers_loading: bool,
    pub printers_loaded_once: bool,
    pub disks: DisksSnapshot,
    pub disks_loading: bool,
    pub disk_dlg: DiskDialog,
    /// `CanFormat` per file system: `Some(tool)` when UDisks lacks that mkfs program.
    pub fs_support: Vec<(FsKind, Option<String>)>,
}

/// Whether a volume gets the Mount / Unmount button. Unmount only where udisks mounts
/// removable media for a user: `/boot/efi`, `/var`, `/swap`, `/nix/store`, the live medium
/// and fstab mounts belong to the running system (the same rule that marks system disks).
/// Mount only for file systems, not for LUKS containers, LVM/RAID members or swap.
pub(crate) fn mount_toggle_offered(fstype: &str, mountpoint: &str) -> bool {
    if !mountpoint.is_empty() {
        return is_user_mountpoint(mountpoint);
    }
    !fstype.is_empty()
        && !matches!(
            fstype,
            "swap" | "crypto_LUKS" | "LVM2_member" | "linux_raid_member" | "zfs_member"
        )
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_apps(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.apps.title"),
            x.round() as i32,
            y.round() as i32,
            (w - 140.0 * s).max(120.0 * s).round() as i32,
            (26.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let ref_hit = SettingsHit::AppsRefresh;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 128.0 * s,
            y,
            128.0 * s,
            28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&ref_hit),
            ref_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_accent,
            c_err,
            ui_font,
        );

        let mut cy = y + 42.0 * s;

        // Section 1: Default Applications -> Searchable Dropdown per role (zero pills!)
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.apps.defaults_hdr"),
            ui_font,
            c_accent,
            c_border,
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.apps.defaults_desc"),
            x.round() as i32,
            (cy + 6.0 * s).round() as i32,
            w.round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += 28.0 * s;

        let dd_w = 220.0 * s;
        let dd_h = 28.0 * s;
        let dd_x = x + w - dd_w;

        for (slot_idx, slot) in st.tools.default_apps.iter().enumerate() {
            let rh = 48.0 * s;
            let role_key = format!("settings.apps.role_{}", slot.id);
            let role_lbl = vexel_i18n::t(&role_key);

            if slot.candidates.is_empty() {
                let cur = if slot.current.is_empty() {
                    "—"
                } else {
                    &slot.current
                };
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (w - 160.0 * s).max(100.0 * s),
                    rh,
                    &role_lbl,
                    None,
                    ui_font,
                    c_text,
                    c_muted,
                );
                text.draw_text_ellipsized(
                    canvas,
                    cur,
                    (x + w - 150.0 * s) as i32,
                    cy as i32,
                    (150.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * s,
                        bold: false,
                        color: c_muted,
                        align: TextAlign::Right,
                    },
                );
            } else {
                let cur_name = slot
                    .candidates
                    .iter()
                    .find(|c| c.desktop_id == slot.current)
                    .map(|c| c.name.as_str())
                    .unwrap_or(if slot.current.is_empty() {
                        "—"
                    } else {
                        slot.current.as_str()
                    });
                let items: Vec<DropdownItem> = slot
                    .candidates
                    .iter()
                    .map(|cand| DropdownItem {
                        label: cand.name.clone(),
                        sub: None,
                        selected: slot.current == cand.desktop_id,
                        hit: SettingsHit::SetDefaultApp(slot_idx, cand.desktop_id.clone()),
                    })
                    .collect();
                let dd_id = DropdownId::DefaultApp(slot_idx);
                let dd_hit = SettingsHit::ToggleDropdown(dd_id);
                self.draw_select_field(
                    canvas,
                    text,
                    s,
                    dd_x,
                    cy + (rh - dd_h) * 0.5,
                    dd_w,
                    dd_h,
                    dd_id,
                    cur_name,
                    st.open_dropdown == Some(dd_id),
                    st.hovered == Some(&dd_hit),
                    slot.candidates.len() > 6,
                    items,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_text,
                    c_muted,
                    ui_font,
                );
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (dd_x - x - 16.0 * s).max(100.0 * s),
                    rh,
                    &role_lbl,
                    None,
                    ui_font,
                    c_text,
                    c_muted,
                );
            }
            cy += rh;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        }

        // Section 2: Autostart Programs
        cy += 20.0 * s;
        let auto_hdr = vexel_i18n::tf(
            "settings.apps.autostart_hdr",
            &[("count", &st.config.autostart.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &auto_hdr, ui_font, c_accent, c_border,
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.apps.autostart_desc"),
            x.round() as i32,
            (cy + 6.0 * s).round() as i32,
            w.round() as i32,
            (18.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        cy += 30.0 * s;

        let add_w = 118.0 * s;
        let inp_w = (w - add_w - 8.0 * s).max(160.0 * s);
        let shown = if st.tools.autostart_input.is_empty() {
            vexel_i18n::t("settings.apps.autostart_placeholder")
        } else if st.tools.autostart_focused {
            format!("{}|", st.tools.autostart_input)
        } else {
            st.tools.autostart_input.clone()
        };
        self.draw_inline_field(
            canvas,
            text,
            s,
            x,
            cy,
            inp_w,
            30.0 * s,
            &shown,
            st.tools.autostart_input.is_empty(),
            st.tools.autostart_focused,
            c_bg,
            c_border,
            c_accent,
            c_text,
            c_muted,
            mono_font,
            SettingsHit::AutostartFocusInput,
        );
        let add_hit = SettingsHit::AutostartAdd;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + inp_w + 8.0 * s,
            cy,
            add_w,
            30.0 * s,
            &vexel_i18n::t("settings.apps.autostart_add"),
            ActionBtnStyle::Primary,
            st.hovered == Some(&add_hit),
            add_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_accent,
            c_err,
            ui_font,
        );
        cy += 42.0 * s;

        if st.config.autostart.is_empty() {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.apps.autostart_empty"),
                x as i32,
                cy as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 30.0 * s);
        } else {
            for (idx, cmd) in st.config.autostart.iter().enumerate() {
                let rh = 36.0 * s;
                text.draw_text_ellipsized(
                    canvas,
                    cmd,
                    x as i32,
                    cy as i32,
                    (w - 40.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.5 * s,
                        bold: false,
                        color: c_text,
                        align: TextAlign::Left,
                    },
                );
                let del_hit = SettingsHit::AutostartRemove(idx);
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 28.0 * s,
                    cy + (rh - 24.0 * s) * 0.5,
                    28.0 * s,
                    24.0 * s,
                    "×",
                    ActionBtnStyle::Danger,
                    st.hovered == Some(&del_hit),
                    del_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_accent,
                    c_err,
                    mono_font,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_printers(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let snap = &st.tools.printers;

        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.printers.title"),
            x.round() as i32,
            y.round() as i32,
            (w - 256.0 * s).max(120.0 * s).round() as i32,
            (26.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let disc_hit = SettingsHit::PrintersDiscover;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 246.0 * s,
            y,
            124.0 * s,
            28.0 * s,
            &vexel_i18n::t("settings.printers.discover"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&disc_hit),
            disc_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_ok,
            c_err,
            ui_font,
        );
        let ref_hit = SettingsHit::PrintersRefresh;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 114.0 * s,
            y,
            114.0 * s,
            28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&ref_hit),
            ref_hit,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
            c_ok,
            c_err,
            ui_font,
        );

        let mut cy = y + 42.0 * s;

        if st.tools.printers_loading && !st.tools.printers_loaded_once {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.scanning"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        if !snap.cups_available {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.printers.cups_unavailable"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        // Section 1: Configured Printers
        let hdr = vexel_i18n::tf(
            "settings.printers.configured_hdr",
            &[("count", &snap.printers.len().to_string())],
        );
        cy = self.draw_section_header(canvas, text, s, x, cy, w, &hdr, ui_font, c_accent, c_border);
        if snap.printers.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.printers.none"),
                x as i32,
                cy as i32,
                w as i32,
                rh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += rh;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        } else {
            for pr in &snap.printers {
                let rh = 52.0 * s;
                let by = cy + (rh - 26.0 * s) * 0.5;
                let test_hit = SettingsHit::PrinterTestPage(pr.name.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 92.0 * s,
                    by,
                    92.0 * s,
                    26.0 * s,
                    &vexel_i18n::t("settings.printers.test_page"),
                    ActionBtnStyle::Secondary,
                    st.hovered == Some(&test_hit),
                    test_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );
                let def_hit = SettingsHit::PrinterSetDefault(pr.name.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 190.0 * s,
                    by,
                    90.0 * s,
                    26.0 * s,
                    &vexel_i18n::t("settings.printers.default_btn"),
                    if pr.is_default {
                        ActionBtnStyle::Success
                    } else {
                        ActionBtnStyle::Ghost
                    },
                    st.hovered == Some(&def_hit),
                    def_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );
                let name_lbl = if pr.is_default {
                    format!("★ {}", pr.name)
                } else {
                    pr.name.clone()
                };
                let sub = if pr.uri.is_empty() {
                    pr.state.as_str()
                } else {
                    pr.uri.as_str()
                };
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (w - 204.0 * s).max(100.0 * s),
                    rh,
                    &name_lbl,
                    Some(sub),
                    ui_font,
                    if pr.is_default { c_ok } else { c_text },
                    c_muted,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 2: Active Jobs
        cy += 18.0 * s;
        let j_hdr = vexel_i18n::tf(
            "settings.printers.jobs_hdr",
            &[("count", &snap.jobs.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &j_hdr, ui_font, c_accent, c_border,
        );
        if snap.jobs.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.printers.no_jobs"),
                x as i32,
                cy as i32,
                w as i32,
                rh as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            cy += rh;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        } else {
            for job in &snap.jobs {
                let rh = 42.0 * s;
                let lbl = format!("{}  ({})", job.id, job.user);
                text.draw_text_ellipsized(
                    canvas,
                    &lbl,
                    x as i32,
                    cy as i32,
                    (w - 110.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.5 * s,
                        bold: false,
                        color: c_text,
                        align: TextAlign::Left,
                    },
                );
                let c_hit = SettingsHit::PrinterCancelJob(job.id.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 96.0 * s,
                    cy + (rh - 26.0 * s) * 0.5,
                    96.0 * s,
                    26.0 * s,
                    &vexel_i18n::t("common.cancel"),
                    ActionBtnStyle::Danger,
                    st.hovered == Some(&c_hit),
                    c_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 3: Discovered Printers
        if !snap.discovered_uris.is_empty() {
            cy += 18.0 * s;
            cy = self.draw_section_header(
                canvas,
                text,
                s,
                x,
                cy,
                w,
                &vexel_i18n::t("settings.printers.discovered_hdr"),
                ui_font,
                c_accent,
                c_border,
            );
            for uri in snap.discovered_uris.iter().take(10) {
                let rh = 40.0 * s;
                text.draw_text_ellipsized(
                    canvas,
                    uri,
                    x as i32,
                    cy as i32,
                    (w - 110.0 * s) as i32,
                    rh as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.8 * s,
                        bold: false,
                        color: c_text_sec,
                        align: TextAlign::Left,
                    },
                );
                let add_hit = SettingsHit::PrinterAddUri(uri.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 96.0 * s,
                    cy + (rh - 26.0 * s) * 0.5,
                    96.0 * s,
                    26.0 * s,
                    &vexel_i18n::t("settings.apps.autostart_add"),
                    ActionBtnStyle::Secondary,
                    st.hovered == Some(&add_hit),
                    add_hit,
                    c_bg,
                    c_surface,
                    c_border,
                    c_accent,
                    c_accent_txt,
                    c_text,
                    c_text_sec,
                    c_muted,
                    c_ok,
                    c_err,
                    ui_font,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_disks(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_warn: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let snap = &st.tools.disks;
        let dlg = &st.tools.disk_dlg;
        let pal = Pal {
            bg: c_bg,
            surface: c_surface,
            border: c_border,
            accent: c_accent,
            accent_txt: c_accent_txt,
            text: c_text,
            text_sec: c_text_sec,
            muted: c_muted,
            ok: c_ok,
            err: c_err,
        };
        let busy = dlg.busy();

        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.disks.title"),
            x.round() as i32,
            y.round() as i32,
            (w - 140.0 * s).max(120.0 * s).round() as i32,
            (26.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let ref_hit = SettingsHit::DisksRefresh;
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 128.0 * s,
            y,
            128.0 * s,
            28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            ActionBtnStyle::Secondary,
            st.hovered == Some(&ref_hit),
            ref_hit,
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
            ui_font,
        );

        let mut cy = y + 42.0 * s;
        if snap.devices.is_empty() {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.disks.none"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        for dev in &snap.devices {
            let mut hdr = format!(
                "{}  ·  {}",
                if dev.model.is_empty() {
                    &dev.path
                } else {
                    &dev.model
                },
                format_bytes_human(dev.size_bytes)
            );
            if !dev.transport.is_empty() {
                hdr.push_str(&format!("  ({})", dev.transport));
            }
            if dev.system {
                hdr.push_str(&format!(
                    "  ·  {}",
                    vexel_i18n::t("settings.disks.system_tag")
                ));
            }
            let form_here = dlg.form.disk() == Some(dev.path.as_str());
            // While a job runs, the drive it works on offers nothing else.
            let job_here = busy && form_here;
            let actions = actions_allowed(dev) && !busy;

            // Header buttons, right to left.
            let bh = 24.0 * s;
            let by = cy - 4.0 * s;
            let mut bx = x + w;
            let mut hdr_btn = |me: &mut Self,
                               canvas: &mut Canvas,
                               text: &mut TextEngine,
                               bw: f32,
                               label: String,
                               style: ActionBtnStyle,
                               hit: SettingsHit| {
                bx -= bw;
                me.disk_btn(
                    canvas,
                    text,
                    s,
                    st,
                    &pal,
                    (bx, by, bw, bh),
                    &label,
                    style,
                    hit,
                );
                bx -= 8.0 * s;
            };
            if dev.removable && !job_here {
                hdr_btn(
                    self,
                    canvas,
                    text,
                    108.0 * s,
                    vexel_i18n::t("settings.disks.eject"),
                    ActionBtnStyle::Danger,
                    SettingsHit::DiskEject(dev.path.clone()),
                );
            }
            if actions {
                hdr_btn(
                    self,
                    canvas,
                    text,
                    118.0 * s,
                    vexel_i18n::t("settings.disks.format"),
                    ActionBtnStyle::Secondary,
                    SettingsHit::DiskOpenFormat(dev.path.clone(), None),
                );
                hdr_btn(
                    self,
                    canvas,
                    text,
                    142.0 * s,
                    vexel_i18n::t("settings.disks.write_image"),
                    ActionBtnStyle::Secondary,
                    SettingsHit::DiskOpenWrite(dev.path.clone()),
                );
            }
            cy = self.draw_section_header(
                canvas,
                text,
                s,
                x,
                cy,
                (bx - x - 2.0 * s).max(120.0 * s),
                &hdr,
                ui_font,
                c_accent,
                c_border,
            );
            if !dev.system && dev.partitions.is_empty() {
                text.draw_text(
                    canvas,
                    &vexel_i18n::t("settings.disks.empty_disk"),
                    x as i32,
                    (cy + 6.0 * s) as i32,
                    w as i32,
                    (20.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.0 * s,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                cy += 28.0 * s;
            }

            // Whole-disk form (or the running job) right under the header.
            let disk_level = form_here
                && (busy
                    || matches!(
                        dlg.form,
                        DiskForm::Format { part: None, .. } | DiskForm::Write { .. }
                    ));
            if disk_level {
                cy = self.disk_form_card(canvas, text, s, x, cy, w, st, &pal, dev);
            }

            for part in &dev.partitions {
                let rh = 54.0 * s;
                let mounted = !part.mountpoint.is_empty();
                let title_p = if part.label.is_empty() {
                    format!("{}  ({})", part.path, part.fstype)
                } else {
                    format!("{}  ·  {} ({})", part.label, part.path, part.fstype)
                };
                let sub = match (part.fsused_bytes, part.fssize_bytes) {
                    (Some(u), Some(t)) if t > 0 => format!(
                        "{}  ·  {} / {}",
                        if mounted { &part.mountpoint } else { "—" },
                        format_bytes_human(u),
                        format_bytes_human(t)
                    ),
                    _ => format!(
                        "{}  ·  {}",
                        if mounted {
                            &part.mountpoint
                        } else {
                            "Unmounted"
                        },
                        format_bytes_human(part.size_bytes)
                    ),
                };

                let mut right_reserve = 0.0;
                if !job_here && mount_toggle_offered(&part.fstype, &part.mountpoint) {
                    let hit = SettingsHit::DiskToggleMount(part.path.clone(), mounted);
                    let lbl = if mounted {
                        vexel_i18n::t("settings.disks.unmount")
                    } else {
                        vexel_i18n::t("settings.disks.mount")
                    };
                    self.disk_btn(
                        canvas,
                        text,
                        s,
                        st,
                        &pal,
                        (
                            x + w - 102.0 * s,
                            cy + (rh - 26.0 * s) * 0.5,
                            102.0 * s,
                            26.0 * s,
                        ),
                        &lbl,
                        ActionBtnStyle::Secondary,
                        hit,
                    );
                    right_reserve = 112.0 * s;
                }
                if actions && part_formattable(dev, &part.path) {
                    let bw = 112.0 * s;
                    self.disk_btn(
                        canvas,
                        text,
                        s,
                        st,
                        &pal,
                        (
                            x + w - right_reserve - bw,
                            cy + (rh - 26.0 * s) * 0.5,
                            bw,
                            26.0 * s,
                        ),
                        &vexel_i18n::t("settings.disks.format"),
                        ActionBtnStyle::Ghost,
                        SettingsHit::DiskOpenFormat(dev.path.clone(), Some(part.path.clone())),
                    );
                    right_reserve += bw + 10.0 * s;
                }
                if right_reserve > 0.0 {
                    right_reserve += 4.0 * s;
                }

                let text_w = (w - right_reserve).max(100.0 * s);
                text.draw_text_ellipsized(
                    canvas,
                    &title_p,
                    x as i32,
                    (cy + 6.0 * s) as i32,
                    text_w as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.2 * s,
                        bold: mounted,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &sub,
                    x as i32,
                    (cy + 25.0 * s) as i32,
                    text_w as i32,
                    (15.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.2 * s,
                        bold: false,
                        color: if mounted { c_ok } else { c_muted },
                        align: TextAlign::Left,
                    },
                );

                if let (Some(u), Some(t)) = (part.fsused_bytes, part.fssize_bytes) {
                    if t > 0 {
                        let frac = (u as f32 / t as f32).clamp(0.0, 1.0);
                        let bw = (text_w - 8.0 * s).max(60.0 * s);
                        canvas.fill_rounded_rect(
                            x,
                            cy + 44.0 * s,
                            bw,
                            3.5 * s,
                            2.0 * s,
                            c_border.with_alpha(120),
                        );
                        canvas.fill_rounded_rect(
                            x,
                            cy + 44.0 * s,
                            (bw * frac).max(4.0 * s),
                            3.5 * s,
                            2.0 * s,
                            if frac > 0.90 { c_warn } else { c_accent },
                        );
                    }
                }
                cy += rh;
                if !busy
                    && dlg.form
                        == (DiskForm::Format {
                            disk: dev.path.clone(),
                            part: Some(part.path.clone()),
                        })
                {
                    cy = self.disk_form_card(canvas, text, s, x, cy, w, st, &pal, dev);
                }
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
            cy += 18.0 * s;
        }
        self.track_bottom(cy);
    }
}

#[cfg(test)]
mod tests {
    use super::mount_toggle_offered;

    #[test]
    fn only_user_mounts_can_be_unmounted() {
        assert!(mount_toggle_offered("exfat", "/run/media/ml/STICK"));
        for sys in [
            "/",
            "/boot",
            "/boot/efi",
            "/nix/store",
            "/var",
            "/swap",
            "/iso",
            "/data",
        ] {
            assert!(!mount_toggle_offered("btrfs", sys), "{sys}");
        }
        assert!(!mount_toggle_offered("swap", "[SWAP]"));
        // Unmounted: file systems can be mounted, containers and members cannot.
        assert!(mount_toggle_offered("ntfs", ""));
        assert!(!mount_toggle_offered("crypto_LUKS", ""));
        assert!(!mount_toggle_offered("LVM2_member", ""));
        assert!(!mount_toggle_offered("swap", ""));
        assert!(!mount_toggle_offered("", ""));
    }
}
