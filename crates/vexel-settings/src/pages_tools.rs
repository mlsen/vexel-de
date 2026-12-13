use vexel_protocol::sys::tools::{
    format_bytes_human, DefaultAppSlot, DisksSnapshot, PrintersSnapshot,
};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct ToolsPageState {
    pub default_apps: Vec<DefaultAppSlot>,
    pub autostart_input: String,
    pub autostart_focused: bool,
    pub printers: PrintersSnapshot,
    pub printers_loading: bool,
    pub disks: DisksSnapshot,
    pub disks_loading: bool,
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
            canvas, &vexel_i18n::t("settings.apps.title"),
            x as i32, y as i32, (w - 150.0 * s).max(120.0 * s) as i32, (26.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 18.0 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let ref_hit = SettingsHit::AppsRefresh;
        self.draw_pill_btn(
            canvas, text, s, x + w - 134.0 * s, y, 134.0 * s, 28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            false, st.hovered == Some(&ref_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, ref_hit,
        );

        let mut cy = y + 40.0 * s;

        // Card 1: Default Applications (xdg-mime)
        let slots = &st.tools.default_apps;
        let slot_rows = slots.len().max(1);
        let c1_h = (56.0 + slot_rows as f32 * 54.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas, &vexel_i18n::t("settings.apps.defaults_hdr"),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        text.draw_text(
            canvas, &vexel_i18n::t("settings.apps.defaults_desc"),
            (x + 14.0 * s) as i32, (cy + 32.0 * s) as i32, (w - 28.0 * s) as i32, (16.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 11.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
        );

        let mut sy = cy + 54.0 * s;
        for (slot_idx, slot) in slots.iter().enumerate() {
            let role_key = format!("settings.apps.role_{}", slot.id);
            let role_lbl = vexel_i18n::t(&role_key);
            text.draw_text(
                canvas, &role_lbl,
                (x + 14.0 * s) as i32, sy as i32, (w - 28.0 * s) as i32, (18.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
            );
            let mut bx = x + 14.0 * s;
            let by = sy + 20.0 * s;
            if slot.candidates.is_empty() {
                let cur = if slot.current.is_empty() { "—" } else { &slot.current };
                text.draw_text(
                    canvas, cur, bx as i32, by as i32, (w - 28.0 * s) as i32, (24.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 11.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
                );
            } else {
                for cand in slot.candidates.iter().take(5) {
                    let bw = 122.0 * s;
                    if bx + bw > x + w - 10.0 * s {
                        break;
                    }
                    let active = slot.current == cand.desktop_id;
                    let hit = SettingsHit::SetDefaultApp(slot_idx, cand.desktop_id.clone());
                    self.draw_pill_btn(
                        canvas, text, s, bx, by, bw, 26.0 * s, &cand.name, active,
                        st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt,
                        c_text, ui_font, hit,
                    );
                    bx += bw + 6.0 * s;
                }
            }
            sy += 54.0 * s;
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Autostart Programs (vexel.kdl `autostart { spawn "..."; }`)
        let auto_rows = st.config.autostart.len().max(1);
        let c2_h = (104.0 + auto_rows as f32 * 34.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas, &vexel_i18n::tf("settings.apps.autostart_hdr", &[("count", &st.config.autostart.len().to_string())]),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        text.draw_text(
            canvas, &vexel_i18n::t("settings.apps.autostart_desc"),
            (x + 14.0 * s) as i32, (cy + 32.0 * s) as i32, (w - 28.0 * s) as i32, (16.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 11.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
        );

        let inp_w = (w - 156.0 * s).max(160.0 * s);
        let shown = if st.tools.autostart_input.is_empty() {
            vexel_i18n::t("settings.apps.autostart_placeholder")
        } else if st.tools.autostart_focused {
            format!("{}|", st.tools.autostart_input)
        } else {
            st.tools.autostart_input.clone()
        };
        self.draw_inline_field(
            canvas, text, s, x + 14.0 * s, cy + 56.0 * s, inp_w, 30.0 * s,
            &shown, st.tools.autostart_input.is_empty(), st.tools.autostart_focused,
            c_bg, c_border, c_accent, c_text, c_muted, mono_font, SettingsHit::AutostartFocusInput,
        );
        let add_hit = SettingsHit::AutostartAdd;
        self.draw_pill_btn(
            canvas, text, s, x + 22.0 * s + inp_w, cy + 56.0 * s, 120.0 * s, 30.0 * s,
            &vexel_i18n::t("settings.apps.autostart_add"),
            true, st.hovered == Some(&add_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, add_hit,
        );

        let mut ay = cy + 96.0 * s;
        if st.config.autostart.is_empty() {
            text.draw_text(
                canvas, &vexel_i18n::t("settings.apps.autostart_empty"),
                (x + 14.0 * s) as i32, ay as i32, (w - 28.0 * s) as i32, (24.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
        } else {
            for (idx, cmd) in st.config.autostart.iter().enumerate() {
                text.draw_text_ellipsized(
                    canvas, cmd, (x + 16.0 * s) as i32, ay as i32, (w - 64.0 * s) as i32, (26.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 11.5 * s, color: c_text, align: TextAlign::Left, ..Default::default() },
                );
                let del_hit = SettingsHit::AutostartRemove(idx);
                self.draw_pill_btn(
                    canvas, text, s, x + w - 42.0 * s, ay, 28.0 * s, 24.0 * s, "×",
                    false, st.hovered == Some(&del_hit), c_surface, c_border, c_err, c_accent_txt,
                    c_err, mono_font, del_hit,
                );
                ay += 34.0 * s;
            }
        }
        self.track_bottom(cy + c2_h);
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
            canvas, &vexel_i18n::t("settings.printers.title"),
            x as i32, y as i32, (w - 250.0 * s).max(120.0 * s) as i32, (26.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 18.0 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let disc_hit = SettingsHit::PrintersDiscover;
        self.draw_pill_btn(
            canvas, text, s, x + w - 246.0 * s, y, 124.0 * s, 28.0 * s,
            &vexel_i18n::t("settings.printers.discover"),
            false, st.hovered == Some(&disc_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, disc_hit,
        );
        let ref_hit = SettingsHit::PrintersRefresh;
        self.draw_pill_btn(
            canvas, text, s, x + w - 114.0 * s, y, 114.0 * s, 28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            false, st.hovered == Some(&ref_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, ref_hit,
        );

        let mut cy = y + 40.0 * s;

        if !snap.cups_available && !st.tools.printers_loading {
            let nh = 74.0 * s;
            canvas.fill_rounded_rect(x, cy, w, nh, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, nh, 8.0 * s, 1.0, c_border);
            text.draw_text(
                canvas, &vexel_i18n::t("settings.printers.cups_unavailable"),
                (x + 14.0 * s) as i32, (cy + 24.0 * s) as i32, (w - 28.0 * s) as i32, (24.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
            self.track_bottom(cy + nh);
            return;
        }

        // Card 1: Configured Printers
        let p_rows = snap.printers.len().max(1);
        let c1_h = (44.0 + p_rows as f32 * 48.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas, &vexel_i18n::tf("settings.printers.configured_hdr", &[("count", &snap.printers.len().to_string())]),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let mut py = cy + 38.0 * s;
        if snap.printers.is_empty() {
            text.draw_text(
                canvas, &vexel_i18n::t("settings.printers.none"),
                (x + 14.0 * s) as i32, (py + 6.0 * s) as i32, (w - 28.0 * s) as i32, (22.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
        } else {
            for pr in &snap.printers {
                let rh = 40.0 * s;
                canvas.fill_rounded_rect(x + 12.0 * s, py, w - 24.0 * s, rh, 6.0 * s, c_bg.with_alpha(130));
                canvas.stroke_rounded_rect(
                    x + 12.0 * s, py, w - 24.0 * s, rh, 6.0 * s, 1.0,
                    if pr.is_default { c_ok.with_alpha(140) } else { c_border },
                );
                let name_lbl = if pr.is_default {
                    format!("★ {}", pr.name)
                } else {
                    pr.name.clone()
                };
                text.draw_text_ellipsized(
                    canvas, &name_lbl, (x + 22.0 * s) as i32, (py + 3.0 * s) as i32, (w - 230.0 * s).max(100.0 * s) as i32, (18.0 * s) as i32,
                    TextStyle { font_family: ui_font, size: 12.5 * s, bold: pr.is_default, color: c_text, align: TextAlign::Left, ..Default::default() },
                );
                let sub = if pr.uri.is_empty() { pr.state.clone() } else { pr.uri.clone() };
                text.draw_text_ellipsized(
                    canvas, &sub, (x + 22.0 * s) as i32, (py + 20.0 * s) as i32, (w - 230.0 * s).max(100.0 * s) as i32, (16.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 10.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
                );
                let def_hit = SettingsHit::PrinterSetDefault(pr.name.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 208.0 * s, py + 7.0 * s, 90.0 * s, 26.0 * s,
                    &vexel_i18n::t("settings.printers.default_btn"),
                    pr.is_default, st.hovered == Some(&def_hit), c_surface, c_border, c_ok,
                    Color::rgba(15, 18, 24, 255), c_text, ui_font, def_hit,
                );
                let test_hit = SettingsHit::PrinterTestPage(pr.name.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 110.0 * s, py + 7.0 * s, 88.0 * s, 26.0 * s,
                    &vexel_i18n::t("settings.printers.test_page"),
                    false, st.hovered == Some(&test_hit), c_surface, c_border, c_accent, c_accent_txt,
                    c_text, ui_font, test_hit,
                );
                py += 48.0 * s;
            }
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Active Print Jobs
        let j_rows = snap.jobs.len().max(1);
        let c2_h = (44.0 + j_rows as f32 * 36.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);
        text.draw_text(
            canvas, &vexel_i18n::tf("settings.printers.jobs_hdr", &[("count", &snap.jobs.len().to_string())]),
            (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let mut jy = cy + 38.0 * s;
        if snap.jobs.is_empty() {
            text.draw_text(
                canvas, &vexel_i18n::t("settings.printers.no_jobs"),
                (x + 14.0 * s) as i32, (jy + 4.0 * s) as i32, (w - 28.0 * s) as i32, (22.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
        } else {
            for job in &snap.jobs {
                let lbl = format!("{}  ({})", job.id, job.user);
                text.draw_text_ellipsized(
                    canvas, &lbl, (x + 16.0 * s) as i32, jy as i32, (w - 130.0 * s) as i32, (26.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 11.5 * s, color: c_text, align: TextAlign::Left, ..Default::default() },
                );
                let c_hit = SettingsHit::PrinterCancelJob(job.id.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 108.0 * s, jy, 92.0 * s, 26.0 * s,
                    &vexel_i18n::t("common.cancel"),
                    false, st.hovered == Some(&c_hit), c_surface, c_border, c_err, c_accent_txt,
                    c_err, ui_font, c_hit,
                );
                jy += 36.0 * s;
            }
        }
        self.track_bottom(cy + c2_h);

        // Card 3: Discovered Network/USB Printers (when discovered)
        if !snap.discovered_uris.is_empty() {
            cy += c2_h + 14.0 * s;
            let c3_h = (44.0 + snap.discovered_uris.len().min(10) as f32 * 36.0) * s;
            canvas.fill_rounded_rect(x, cy, w, c3_h, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, c3_h, 8.0 * s, 1.0, c_border);
            text.draw_text(
                canvas, &vexel_i18n::t("settings.printers.discovered_hdr"),
                (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 28.0 * s) as i32, (20.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
            );
            let mut uy = cy + 38.0 * s;
            for uri in snap.discovered_uris.iter().take(10) {
                text.draw_text_ellipsized(
                    canvas, uri, (x + 16.0 * s) as i32, uy as i32, (w - 130.0 * s) as i32, (26.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 10.5 * s, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
                );
                let add_hit = SettingsHit::PrinterAddUri(uri.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 108.0 * s, uy, 92.0 * s, 26.0 * s,
                    &vexel_i18n::t("settings.apps.autostart_add"),
                    false, st.hovered == Some(&add_hit), c_surface, c_border, c_accent, c_accent_txt,
                    c_text, ui_font, add_hit,
                );
                uy += 36.0 * s;
            }
            self.track_bottom(cy + c3_h);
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
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let snap = &st.tools.disks;

        text.draw_text(
            canvas, &vexel_i18n::t("settings.disks.title"),
            x as i32, y as i32, (w - 150.0 * s).max(120.0 * s) as i32, (26.0 * s) as i32,
            TextStyle { font_family: ui_font, size: 18.0 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
        );
        let ref_hit = SettingsHit::DisksRefresh;
        self.draw_pill_btn(
            canvas, text, s, x + w - 134.0 * s, y, 134.0 * s, 28.0 * s,
            &vexel_i18n::t("settings.displays.refresh"),
            false, st.hovered == Some(&ref_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, ref_hit,
        );

        let mut cy = y + 40.0 * s;
        if snap.devices.is_empty() {
            let nh = 74.0 * s;
            canvas.fill_rounded_rect(x, cy, w, nh, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, nh, 8.0 * s, 1.0, c_border);
            text.draw_text(
                canvas, &vexel_i18n::t("settings.disks.none"),
                (x + 14.0 * s) as i32, (cy + 24.0 * s) as i32, (w - 28.0 * s) as i32, (24.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 12.0 * s, color: c_muted, align: TextAlign::Left, ..Default::default() },
            );
            self.track_bottom(cy + nh);
            return;
        }

        for dev in &snap.devices {
            let p_rows = dev.partitions.len().max(1);
            let ch = (48.0 + p_rows as f32 * 52.0) * s;
            canvas.fill_rounded_rect(x, cy, w, ch, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, ch, 8.0 * s, 1.0, c_border);

            let mut hdr = format!(
                "{}  ·  {}",
                if dev.model.is_empty() { &dev.path } else { &dev.model },
                format_bytes_human(dev.size_bytes)
            );
            if !dev.transport.is_empty() {
                hdr.push_str(&format!("  ({})", dev.transport));
            }
            text.draw_text_ellipsized(
                canvas, &hdr,
                (x + 14.0 * s) as i32, (cy + 12.0 * s) as i32, (w - 150.0 * s).max(120.0 * s) as i32, (22.0 * s) as i32,
                TextStyle { font_family: ui_font, size: 13.5 * s, bold: true, color: c_text, align: TextAlign::Left, ..Default::default() },
            );
            if dev.removable {
                let ej_hit = SettingsHit::DiskEject(dev.path.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 122.0 * s, cy + 10.0 * s, 108.0 * s, 26.0 * s,
                    &vexel_i18n::t("settings.disks.eject"),
                    false, st.hovered == Some(&ej_hit), c_surface, c_border, c_warn,
                    Color::rgba(15, 18, 24, 255), c_text, ui_font, ej_hit,
                );
            }

            let mut py = cy + 42.0 * s;
            for part in &dev.partitions {
                let rh = 44.0 * s;
                canvas.fill_rounded_rect(x + 12.0 * s, py, w - 24.0 * s, rh, 6.0 * s, c_bg.with_alpha(130));
                canvas.stroke_rounded_rect(x + 12.0 * s, py, w - 24.0 * s, rh, 6.0 * s, 1.0, c_border);

                let mounted = !part.mountpoint.is_empty();
                let title_p = if part.label.is_empty() {
                    format!("{}  ({})", part.path, part.fstype)
                } else {
                    format!("{}  ·  {} ({})", part.label, part.path, part.fstype)
                };
                text.draw_text_ellipsized(
                    canvas, &title_p, (x + 22.0 * s) as i32, (py + 3.0 * s) as i32, (w - 160.0 * s) as i32, (18.0 * s) as i32,
                    TextStyle { font_family: ui_font, size: 12.0 * s, bold: mounted, color: c_text, align: TextAlign::Left, ..Default::default() },
                );

                let sub = match (part.fsused_bytes, part.fssize_bytes) {
                    (Some(u), Some(t)) if t > 0 => format!(
                        "{}  ·  {} / {}",
                        if mounted { &part.mountpoint } else { "—" },
                        format_bytes_human(u),
                        format_bytes_human(t)
                    ),
                    _ => format!(
                        "{}  ·  {}",
                        if mounted { &part.mountpoint } else { "Unmounted" },
                        format_bytes_human(part.size_bytes)
                    ),
                };
                text.draw_text_ellipsized(
                    canvas, &sub, (x + 22.0 * s) as i32, (py + 21.0 * s) as i32, (w - 160.0 * s) as i32, (15.0 * s) as i32,
                    TextStyle { font_family: mono_font, monospace: true, size: 10.0 * s, color: if mounted { c_ok } else { c_muted }, align: TextAlign::Left, ..Default::default() },
                );

                // Usage bar if mounted & sizes known
                if let (Some(u), Some(t)) = (part.fsused_bytes, part.fssize_bytes) {
                    if t > 0 {
                        let frac = (u as f32 / t as f32).clamp(0.0, 1.0);
                        let bw = (w - 170.0 * s).max(60.0 * s);
                        canvas.fill_rounded_rect(x + 22.0 * s, py + 37.0 * s, bw, 3.5 * s, 2.0 * s, c_border.with_alpha(120));
                        canvas.fill_rounded_rect(
                            x + 22.0 * s, py + 37.0 * s, (bw * frac).max(4.0 * s), 3.5 * s, 2.0 * s,
                            if frac > 0.90 { c_warn } else { c_accent },
                        );
                    }
                }

                // Mount / Unmount button for non-root partitions
                let is_sys_mount = matches!(part.mountpoint.as_str(), "/" | "/boot" | "/nix" | "/home" | "/var/log");
                if !is_sys_mount && !part.fstype.is_empty() && part.fstype != "swap" {
                    let hit = SettingsHit::DiskToggleMount(part.path.clone(), mounted);
                    let lbl = if mounted {
                        vexel_i18n::t("settings.disks.unmount")
                    } else {
                        vexel_i18n::t("settings.disks.mount")
                    };
                    self.draw_pill_btn(
                        canvas, text, s, x + w - 118.0 * s, py + 9.0 * s, 96.0 * s, 26.0 * s, &lbl,
                        false, st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt,
                        c_text_sec, ui_font, hit,
                    );
                }
                py += 52.0 * s;
            }
            self.track_bottom(cy + ch);
            cy += ch + 14.0 * s;
        }
    }
}
