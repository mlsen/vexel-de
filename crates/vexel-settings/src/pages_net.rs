use vexel_protocol::sys::network::{ConnectionIp4, NetworkSnapshot, WifiKeyKind};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::fields::{PageInput, TextField};
use crate::pages_disks::Pal;
use crate::pages_vpn::VpnPageState;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Default)]
pub struct NetPageState {
    pub snapshot: NetworkSnapshot,
    pub loading: bool,
    pub loaded_once: bool,
    pub pw_ssid: Option<String>,
    pub pw_text: PageInput,
    /// Connecting to `pw_ssid` just failed, which is why the password is asked for.
    pub pw_retry: bool,
    pub edit_uuid: Option<String>,
    pub edit_name: String,
    /// The settings of `edit_uuid` are not known yet: nothing to edit or save.
    pub edit_loading: bool,
    pub edit_manual: bool,
    pub edit_addr: PageInput,
    pub edit_gateway: PageInput,
    pub edit_dns: PageInput,
    /// SSID and password of the hotspot this window started; shown while it is on.
    pub hotspot_secret: Option<(String, String)>,
    pub vpn: VpnPageState,
}

impl NetPageState {
    /// The name of a saved connection or VPN profile.
    pub fn connection_name(&self, uuid: &str) -> String {
        self.snapshot
            .saved_connections
            .iter()
            .chain(&self.snapshot.vpn_connections)
            .find(|c| c.uuid == uuid)
            .map_or_else(|| uuid.to_string(), |c| c.name.clone())
    }

    /// A VPN that a plugin of NetworkManager connects, and that may need a login for it.
    pub fn is_plugin_vpn(&self, uuid: &str) -> bool {
        let mut profiles = self.snapshot.vpn_connections.iter();
        profiles.any(|c| c.uuid == uuid && c.kind == "vpn")
    }

    pub fn open_ip4_editor(&mut self, uuid: String, name: String) {
        self.edit_uuid = Some(uuid);
        self.edit_name = name;
        self.edit_loading = true;
    }

    /// The IPv4 settings of `uuid` arrived. If they could not be read the editor closes: it
    /// would show DHCP, and saving that drops a fixed address.
    pub fn fill_ip4_editor(
        &mut self,
        uuid: &str,
        ip4: Result<ConnectionIp4, String>,
    ) -> Result<(), String> {
        if self.edit_uuid.as_deref() != Some(uuid) || !self.edit_loading {
            return Ok(());
        }
        let ip4 = ip4.inspect_err(|_| self.edit_uuid = None)?;
        self.edit_loading = false;
        self.edit_manual = ip4.method.eq_ignore_ascii_case("manual");
        self.edit_addr.set(ip4.addr);
        self.edit_gateway.set(ip4.gateway);
        self.edit_dns.set(ip4.dns);
        Ok(())
    }

    /// Opens the password field for `ssid`.
    pub fn ask_password(&mut self, ssid: String, retry: bool) {
        self.pw_ssid = Some(ssid);
        self.pw_text = PageInput::password();
        self.pw_retry = retry;
    }

    /// Connecting to `ssid` failed. The password may have changed on the router, so ask for
    /// it, unless the network takes none or a password is being typed already.
    /// Returns whether the field was opened.
    pub fn ask_password_after_failure(&mut self, ssid: &str) -> bool {
        let takes_key = self.snapshot.wifi_networks.iter().any(|ap| {
            ap.ssid == ssid && matches!(WifiKeyKind::from_security(&ap.security), Ok(Some(_)))
        });
        if !takes_key || self.pw_ssid.is_some() {
            return false;
        }
        self.ask_password(ssid.to_string(), true);
        true
    }
}

/// A fresh WPA password for the hotspot (`xxxx-xxxx-xxxx`, about 59 bits): every start gets
/// its own instead of one fixed, publicly known string. Letters and digits that are easy to
/// tell apart when read off the screen.
pub fn generate_hotspot_password() -> Result<String, String> {
    use std::io::Read;
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut out = String::with_capacity(14);
    let mut urandom =
        std::fs::File::open("/dev/urandom").map_err(|e| format!("/dev/urandom: {e}"))?;
    let mut byte = [0u8; 1];
    while out.len() < 14 {
        if out.len() == 4 || out.len() == 9 {
            out.push('-');
            continue;
        }
        urandom
            .read_exact(&mut byte)
            .map_err(|e| format!("/dev/urandom: {e}"))?;
        // Rejection sampling: 248 is the largest multiple of 31 below 256.
        if byte[0] < 248 {
            out.push(ALPHABET[(byte[0] % 31) as usize] as char);
        }
    }
    Ok(out)
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_network(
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
        let net = st.net;
        let snap = &net.snapshot;

        let title = vexel_i18n::t("settings.network.title");
        text.draw_text_ellipsized(
            canvas,
            &title,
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

        let scan_hit = SettingsHit::NetRescan;
        let scan_lbl = if net.loading {
            vexel_i18n::t("settings.network.scanning")
        } else {
            vexel_i18n::t("settings.network.rescan")
        };
        self.draw_action_btn(
            canvas,
            text,
            s,
            x + w - 122.0 * s,
            y,
            122.0 * s,
            28.0 * s,
            &scan_lbl,
            ActionBtnStyle::Secondary,
            st.hovered == Some(&scan_hit),
            scan_hit,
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

        if net.loading && !net.loaded_once {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.scanning"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.2 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        if !snap.available {
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.nm_unavailable"),
                x as i32,
                (cy + 8.0 * s) as i32,
                w as i32,
                (26.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.2 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + 40.0 * s);
            return;
        }

        // Section 1: Wireless Switches (replaces header pills!)
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.network.title"),
            ui_font,
            c_accent,
            c_border,
        );

        let wifi_raw = vexel_i18n::t("settings.network.wifi_on");
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            wifi_raw.split(':').next().unwrap_or(&wifi_raw).trim(),
            None,
            snap.wifi_enabled,
            SettingsHit::ToggleWifi,
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_muted,
            ui_font,
        );

        let hs_raw = vexel_i18n::t("settings.network.hotspot_on");
        // The password to hand to the devices that should join.
        let hotspot_desc = net
            .hotspot_secret
            .as_ref()
            .filter(|_| snap.hotspot_active)
            .map(|(ssid, pw)| {
                format!(
                    "{} {pw}",
                    vexel_i18n::tf("settings.network.pw_prompt", &[("ssid", ssid)])
                )
            });
        cy = self.draw_switch_row(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            hs_raw.split(':').next().unwrap_or(&hs_raw).trim(),
            hotspot_desc.as_deref(),
            snap.hotspot_active,
            SettingsHit::NetToggleHotspot,
            st.hovered,
            c_bg,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_muted,
            ui_font,
        );

        // Section 2: Active Network Interfaces
        cy += 18.0 * s;
        cy = self.draw_section_header(
            canvas,
            text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.network.interfaces_hdr"),
            ui_font,
            c_accent,
            c_border,
        );
        if snap.devices.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.no_interfaces"),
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
            for dev in &snap.devices {
                let connected = dev.state.starts_with("connected");
                let rh = 52.0 * s;
                // The tunnel of a VPN, which is disconnected in its own row below.
                let tunnel = dev.kind == "tun" && dev.connection == dev.device;
                let title_str = if tunnel {
                    format!("VPN  ·  {}", dev.device)
                } else if dev.connection.is_empty() {
                    format!("{} ({})", dev.device, dev.kind)
                } else {
                    format!("{}  ·  {} ({})", dev.connection, dev.device, dev.kind)
                };
                let mut meta_parts = Vec::new();
                if !dev.ip4.is_empty() {
                    meta_parts.push(format!("IP {}", dev.ip4));
                }
                if !dev.gateway.is_empty() {
                    meta_parts.push(format!("GW {}", dev.gateway));
                }
                if !dev.dns.is_empty() {
                    meta_parts.push(format!("DNS {}", dev.dns.join(", ")));
                }
                if !dev.mac.is_empty() {
                    meta_parts.push(format!("MAC {}", dev.mac));
                }
                let meta = if meta_parts.is_empty() {
                    vexel_protocol::sys::network::device_state_label(&dev.state)
                } else {
                    meta_parts.join("  ·  ")
                };

                let right_reserve = if connected && !tunnel {
                    let hit = SettingsHit::NetDisconnectDevice(dev.device.clone());
                    self.draw_action_btn(
                        canvas,
                        text,
                        s,
                        x + w - 98.0 * s,
                        cy + (rh - 26.0 * s) * 0.5,
                        98.0 * s,
                        26.0 * s,
                        &vexel_i18n::t("settings.network.disconnect"),
                        ActionBtnStyle::Danger,
                        st.hovered == Some(&hit),
                        hit,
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
                    112.0 * s
                } else {
                    0.0
                };
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (w - right_reserve).max(100.0 * s),
                    rh,
                    &title_str,
                    Some(&meta),
                    ui_font,
                    if connected { c_ok } else { c_text },
                    c_muted,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 3: Wi-Fi Networks
        cy += 18.0 * s;
        let wifi_hdr = vexel_i18n::tf(
            "settings.network.wifi_list_hdr",
            &[("count", &snap.wifi_networks.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &wifi_hdr, ui_font, c_accent, c_border,
        );

        // Inline password prompt when connecting to new secured SSID
        if let Some(ref target_ssid) = net.pw_ssid {
            let ph = 80.0 * s;
            let py = cy + 8.0 * s;
            canvas.fill_rounded_rect(x, py, w, ph, 6.0 * s, c_surface.with_alpha(110));
            canvas.stroke_rounded_rect(x, py, w, ph, 6.0 * s, 1.3 * s, c_accent);
            let plbl = vexel_i18n::tf(
                if net.pw_retry {
                    "settings.network.pw_retry"
                } else {
                    "settings.network.pw_prompt"
                },
                &[("ssid", target_ssid)],
            );
            text.draw_text_ellipsized(
                canvas,
                &plbl,
                (x + 12.0 * s) as i32,
                (py + 8.0 * s) as i32,
                (w - 24.0 * s) as i32,
                (18.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let field_w = (w - 224.0 * s).max(150.0 * s);
            self.draw_text_field(
                canvas,
                text,
                s,
                (x + 12.0 * s, py + 36.0 * s, field_w, 30.0 * s),
                st,
                TextField::WifiPassword,
                &net.pw_text,
                &vexel_i18n::t("settings.network.pw_placeholder"),
            );
            let conn_hit = SettingsHit::NetPwSubmit;
            self.draw_action_btn(
                canvas,
                text,
                s,
                x + field_w + 20.0 * s,
                py + 36.0 * s,
                96.0 * s,
                30.0 * s,
                &vexel_i18n::t("settings.network.connect"),
                ActionBtnStyle::Primary,
                st.hovered == Some(&conn_hit),
                conn_hit,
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
            let can_hit = SettingsHit::NetPwCancel;
            self.draw_action_btn(
                canvas,
                text,
                s,
                x + field_w + 122.0 * s,
                py + 36.0 * s,
                92.0 * s,
                30.0 * s,
                &vexel_i18n::t("common.cancel"),
                ActionBtnStyle::Ghost,
                st.hovered == Some(&can_hit),
                can_hit,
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
            cy = py + ph + 10.0 * s;
        }

        if !snap.wifi_enabled {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.wifi_disabled"),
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
        } else if snap.wifi_networks.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.no_wifi"),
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
            for (idx, ap) in snap.wifi_networks.iter().enumerate() {
                let rh = 46.0 * s;
                if ap.in_use {
                    canvas.fill_rounded_rect(
                        x,
                        cy + 2.0 * s,
                        w,
                        rh - 4.0 * s,
                        5.0 * s,
                        c_accent.with_alpha(18),
                    );
                }
                draw_signal_bars(
                    canvas,
                    x + 4.0 * s,
                    cy + (rh - 15.0 * s) * 0.5,
                    s,
                    ap.signal,
                    if ap.in_use { c_ok } else { c_accent },
                    c_border,
                );
                let band = if ap.freq_mhz >= 4900 {
                    "5 GHz"
                } else if ap.freq_mhz >= 2400 {
                    "2.4 GHz"
                } else {
                    ""
                };
                let sub = if ap.is_secured() {
                    if band.is_empty() {
                        format!("{} · {}%", ap.security, ap.signal)
                    } else {
                        format!("{} · {} · {}%", ap.security, band, ap.signal)
                    }
                } else {
                    let open = vexel_i18n::t("settings.network.open");
                    format!("{open} · {}%", ap.signal)
                };

                let hit = SettingsHit::NetWifiAction(idx);
                let btn_lbl = if ap.in_use {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 102.0 * s,
                    cy + (rh - 26.0 * s) * 0.5,
                    102.0 * s,
                    26.0 * s,
                    &btn_lbl,
                    if ap.in_use {
                        ActionBtnStyle::Success
                    } else {
                        ActionBtnStyle::Secondary
                    },
                    st.hovered == Some(&hit),
                    hit,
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
                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x + 28.0 * s,
                    cy,
                    (w - 142.0 * s).max(80.0 * s),
                    rh,
                    &ap.ssid,
                    Some(&sub),
                    ui_font,
                    if ap.in_use { c_ok } else { c_text },
                    c_muted,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }

        // Section 4: VPN Profiles
        cy += 18.0 * s;
        let vpn_hdr = vexel_i18n::tf(
            "settings.network.vpn_hdr",
            &[("count", &snap.vpn_connections.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &vpn_hdr, ui_font, c_accent, c_border,
        );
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
        if let Some(form) = &net.vpn.form {
            cy = self.draw_vpn_form(canvas, text, s, (x, cy, w), st, form, &pal);
        }
        let rh = 54.0 * s;
        let import_w = 126.0 * s;
        self.draw_row_info(
            canvas,
            text,
            s,
            x,
            cy,
            w - import_w - 14.0 * s,
            rh,
            &vexel_i18n::t("settings.vpn.import_title"),
            Some(&vexel_i18n::t("settings.vpn.import_desc")),
            ui_font,
            c_text,
            c_muted,
        );
        self.disk_btn(
            canvas,
            text,
            s,
            st,
            &pal,
            (x + w - import_w, cy + 13.0 * s, import_w, 28.0 * s),
            &vexel_i18n::t(if net.vpn.importing {
                "settings.vpn.importing"
            } else {
                "settings.vpn.import"
            }),
            ActionBtnStyle::Secondary,
            SettingsHit::NetVpnImport,
        );
        cy += rh;
        self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        for vpn in &snap.vpn_connections {
            let rh = 44.0 * s;
            let by = cy + (rh - 26.0 * s) * 0.5;
            let del_hit = SettingsHit::NetDeleteConn(vpn.uuid.clone());
            self.draw_action_btn(
                canvas,
                text,
                s,
                x + w - 28.0 * s,
                by,
                28.0 * s,
                26.0 * s,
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
                c_ok,
                c_err,
                mono_font,
            );
            let tog_hit = SettingsHit::NetToggleConn(vpn.uuid.clone(), vpn.active);
            let tog_lbl = if vpn.active {
                vexel_i18n::t("settings.network.disconnect")
            } else {
                vexel_i18n::t("settings.network.connect")
            };
            self.draw_action_btn(
                canvas,
                text,
                s,
                x + w - 134.0 * s,
                by,
                98.0 * s,
                26.0 * s,
                &tog_lbl,
                if vpn.active {
                    ActionBtnStyle::Success
                } else {
                    ActionBtnStyle::Secondary
                },
                st.hovered == Some(&tog_hit),
                tog_hit,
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
            let plugin = vpn.kind == "vpn";
            let edit_w = if plugin { 98.0 * s } else { 0.0 };
            if plugin {
                self.disk_btn(
                    canvas,
                    text,
                    s,
                    st,
                    &pal,
                    (x + w - 240.0 * s, by, edit_w, 26.0 * s),
                    &vexel_i18n::t("settings.vpn.edit"),
                    ActionBtnStyle::Ghost,
                    SettingsHit::NetVpnEdit(vpn.uuid.clone()),
                );
            }
            let kind = if plugin { "VPN" } else { "WireGuard" };
            self.draw_row_info(
                canvas,
                text,
                s,
                x,
                cy,
                (w - 148.0 * s - edit_w).max(80.0 * s),
                rh,
                &format!("{}  ({kind})", vpn.name),
                None,
                ui_font,
                if vpn.active { c_ok } else { c_text },
                c_muted,
            );
            cy += rh;
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        }

        // Section 5: Saved Connections & Static IPv4/DNS Editor
        cy += 18.0 * s;
        let saved_hdr = vexel_i18n::tf(
            "settings.network.saved_hdr",
            &[("count", &snap.saved_connections.len().to_string())],
        );
        cy = self.draw_section_header(
            canvas, text, s, x, cy, w, &saved_hdr, ui_font, c_accent, c_border,
        );

        if net.edit_uuid.is_some() {
            let eh = 144.0 * s;
            let ey = cy + 8.0 * s;
            canvas.fill_rounded_rect(x, ey, w, eh, 6.0 * s, c_surface.with_alpha(110));
            canvas.stroke_rounded_rect(x, ey, w, eh, 6.0 * s, 1.3 * s, c_accent);

            let ehdr = vexel_i18n::tf(
                "settings.network.ip4_editor_hdr",
                &[("name", &net.edit_name)],
            );
            let man_lbl = vexel_i18n::t("settings.network.ip4_manual");
            let ip_tabs = [
                (
                    "DHCP (Auto)",
                    !net.edit_manual,
                    SettingsHit::NetEditSetManual(false),
                ),
                (
                    man_lbl.as_str(),
                    net.edit_manual,
                    SettingsHit::NetEditSetManual(true),
                ),
            ];
            let tabs_left = if net.edit_loading {
                x + w
            } else {
                self.draw_underline_tabs(
                    canvas,
                    text,
                    s,
                    x + w - 12.0 * s,
                    ey + 4.0 * s,
                    28.0 * s,
                    &ip_tabs,
                    st.hovered,
                    c_border,
                    c_accent,
                    c_text,
                    c_text_sec,
                    c_muted,
                    ui_font,
                )
            };
            text.draw_text_ellipsized(
                canvas,
                &ehdr,
                (x + 12.0 * s) as i32,
                (ey + 8.0 * s) as i32,
                (tabs_left - x - 24.0 * s).max(100.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            if net.edit_loading {
                text.draw_text(
                    canvas,
                    &vexel_i18n::t("settings.network.ip4_loading"),
                    (x + 12.0 * s) as i32,
                    (ey + 58.0 * s) as i32,
                    (w - 24.0 * s) as i32,
                    (28.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.8 * s,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            } else {
                let col_w = ((w - 40.0 * s) / 3.0).max(110.0 * s);
                let fields = [
                    (
                        "IPv4 / CIDR",
                        &net.edit_addr,
                        "192.168.1.50/24",
                        TextField::Ip4Addr,
                    ),
                    (
                        "Gateway",
                        &net.edit_gateway,
                        "192.168.1.1",
                        TextField::Ip4Gateway,
                    ),
                    ("DNS", &net.edit_dns, "1.1.1.1,9.9.9.9", TextField::Ip4Dns),
                ];
                for (i, (flbl, val, ph, kind)) in fields.into_iter().enumerate() {
                    let fx = x + 12.0 * s + (i as f32) * (col_w + 8.0 * s);
                    text.draw_text(
                        canvas,
                        flbl,
                        fx as i32,
                        (ey + 40.0 * s) as i32,
                        col_w as i32,
                        (16.0 * s) as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 10.5 * s,
                            color: c_muted,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    self.draw_text_field(
                        canvas,
                        text,
                        s,
                        (fx, ey + 58.0 * s, col_w, 28.0 * s),
                        st,
                        kind,
                        val,
                        ph,
                    );
                }

                let save_hit = SettingsHit::NetEditSave;
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 196.0 * s,
                    ey + 102.0 * s,
                    104.0 * s,
                    28.0 * s,
                    &vexel_i18n::t("common.save"),
                    ActionBtnStyle::Primary,
                    st.hovered == Some(&save_hit),
                    save_hit,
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
            }
            let close_hit = SettingsHit::NetEditClose;
            self.draw_action_btn(
                canvas,
                text,
                s,
                x + w - 84.0 * s,
                ey + 102.0 * s,
                72.0 * s,
                28.0 * s,
                &vexel_i18n::t("common.close"),
                ActionBtnStyle::Ghost,
                st.hovered == Some(&close_hit),
                close_hit,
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
            cy = ey + eh + 10.0 * s;
        }

        if snap.saved_connections.is_empty() {
            let rh = 38.0 * s;
            text.draw_text(
                canvas,
                &vexel_i18n::t("settings.network.no_saved"),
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
            self.track_bottom(cy + rh);
        } else {
            for conn in &snap.saved_connections {
                let rh = 44.0 * s;
                let by = cy + (rh - 26.0 * s) * 0.5;
                let kind_short = match conn.kind.as_str() {
                    "802-11-wireless" => "Wi-Fi",
                    "802-3-ethernet" => "LAN",
                    other => other,
                };

                let del_hit = SettingsHit::NetDeleteConn(conn.uuid.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 28.0 * s,
                    by,
                    28.0 * s,
                    26.0 * s,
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
                    c_ok,
                    c_err,
                    mono_font,
                );
                let tog_hit = SettingsHit::NetToggleConn(conn.uuid.clone(), conn.active);
                let tog_lbl = if conn.active {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 122.0 * s,
                    by,
                    86.0 * s,
                    26.0 * s,
                    &tog_lbl,
                    if conn.active {
                        ActionBtnStyle::Success
                    } else {
                        ActionBtnStyle::Secondary
                    },
                    st.hovered == Some(&tog_hit),
                    tog_hit,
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
                let ip_hit = SettingsHit::NetEditConn(conn.uuid.clone(), conn.name.clone());
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 198.0 * s,
                    by,
                    68.0 * s,
                    26.0 * s,
                    "IP / DNS",
                    if net.edit_uuid.as_deref() == Some(conn.uuid.as_str()) {
                        ActionBtnStyle::Primary
                    } else {
                        ActionBtnStyle::Secondary
                    },
                    st.hovered == Some(&ip_hit),
                    ip_hit,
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
                    mono_font,
                );
                let auto_hit =
                    SettingsHit::NetToggleAutoconnect(conn.uuid.clone(), !conn.autoconnect);
                self.draw_action_btn(
                    canvas,
                    text,
                    s,
                    x + w - 266.0 * s,
                    by,
                    60.0 * s,
                    26.0 * s,
                    if conn.autoconnect { "Auto ✓" } else { "Auto" },
                    if conn.autoconnect {
                        ActionBtnStyle::Secondary
                    } else {
                        ActionBtnStyle::Ghost
                    },
                    st.hovered == Some(&auto_hit),
                    auto_hit,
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

                self.draw_row_info(
                    canvas,
                    text,
                    s,
                    x,
                    cy,
                    (w - 280.0 * s).max(80.0 * s),
                    rh,
                    &format!("{}  ·  {}", conn.name, kind_short),
                    None,
                    ui_font,
                    if conn.active { c_ok } else { c_text },
                    c_muted,
                );
                cy += rh;
                self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_inline_field(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        display_text: &str,
        is_placeholder: bool,
        focused: bool,
        bg: Color,
        border: Color,
        accent: Color,
        fg: Color,
        muted: Color,
        font: Option<&str>,
        hit: SettingsHit,
    ) {
        canvas.fill_rounded_rect(x, y, w, h, 5.0 * s, bg);
        canvas.stroke_rounded_rect(
            x,
            y,
            w,
            h,
            5.0 * s,
            if focused { 1.4 * s } else { 1.0 },
            if focused { accent } else { border },
        );
        text.draw_text_ellipsized(
            canvas,
            display_text,
            (x + 8.0 * s) as i32,
            y as i32,
            (w - 16.0 * s).max(20.0) as i32,
            h as i32,
            TextStyle {
                font_family: font,
                monospace: true,
                size: 11.5 * s,
                bold: false,
                color: if is_placeholder { muted } else { fg },
                align: TextAlign::Left,
            },
        );
        self.push_hit(x, y, w, h, hit);
    }
}

fn draw_signal_bars(
    canvas: &mut Canvas,
    x: f32,
    y: f32,
    s: f32,
    signal: u8,
    active_col: Color,
    dim_col: Color,
) {
    let bars = if signal >= 75 {
        4
    } else if signal >= 50 {
        3
    } else if signal >= 25 {
        2
    } else if signal > 0 {
        1
    } else {
        0
    };
    let bw = (3.0 * s).round().max(2.0);
    let bgap = (2.0 * s).round().max(1.0);
    let max_h = (15.0 * s).round().max(10.0);
    for i in 0..4 {
        let bh = (max_h * ((i + 1) as f32 / 4.0)).round().max(3.0);
        let bx = x + (i as f32) * (bw + bgap);
        let by = y + (max_h - bh);
        canvas.fill_rounded_rect(
            bx,
            by,
            bw,
            bh,
            1.0,
            if i < bars { active_col } else { dim_col },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ip_editor_waits_for_the_settings_and_closes_without_them() {
        let mut net = NetPageState::default();
        net.open_ip4_editor("u1".into(), "Kabel".into());
        assert!(net.edit_loading);
        let fixed = ConnectionIp4 {
            method: "manual".into(),
            addr: "192.168.1.50/24".into(),
            gateway: "192.168.1.1".into(),
            dns: String::new(),
        };
        // The answer for the one opened before.
        assert_eq!(net.fill_ip4_editor("u0", Ok(fixed.clone())), Ok(()));
        assert!(net.edit_loading);
        assert_eq!(net.fill_ip4_editor("u1", Ok(fixed.clone())), Ok(()));
        assert!(net.edit_manual && !net.edit_loading);
        assert_eq!(&*net.edit_addr.text(), "192.168.1.50/24");

        net.open_ip4_editor("u1".into(), "Kabel".into());
        let err = Err("timeout".to_string());
        assert_eq!(net.fill_ip4_editor("u1", err), Err("timeout".into()));
        assert_eq!(net.edit_uuid, None);
    }

    #[test]
    fn a_failed_connection_asks_for_the_password_again() {
        let ap = |ssid: &str, security: &str| vexel_protocol::sys::network::WifiNetwork {
            ssid: ssid.into(),
            bssid: String::new(),
            signal: 70,
            security: security.into(),
            in_use: false,
            saved: true,
            freq_mhz: 5180,
        };
        let mut net = NetPageState::default();
        net.snapshot.wifi_networks = vec![
            ap("Home", "WPA2"),
            ap("Cafe", ""),
            ap("Work", "WPA2 802.1X"),
        ];
        // No key to ask for.
        assert!(!net.ask_password_after_failure("Cafe"));
        assert!(!net.ask_password_after_failure("Work"));
        assert!(!net.ask_password_after_failure("Gone"));
        assert!(net.ask_password_after_failure("Home"));
        assert_eq!((net.pw_ssid.as_deref(), net.pw_retry), (Some("Home"), true));
        // A field the user is filling in is left alone.
        net.ask_password("Other".into(), false);
        assert!(!net.ask_password_after_failure("Home"));
        assert_eq!(net.pw_ssid.as_deref(), Some("Other"));
    }

    #[test]
    fn hotspot_passwords_are_random_and_valid_wpa_keys() {
        let a = generate_hotspot_password().unwrap();
        let b = generate_hotspot_password().unwrap();
        assert_ne!(a, b);
        for pw in [&a, &b] {
            assert_eq!(pw.len(), 14, "{pw}");
            assert!((8..=63).contains(&pw.len()));
            let groups: Vec<&str> = pw.split('-').collect();
            assert_eq!(groups.len(), 3, "{pw}");
            assert!(groups.iter().all(|g| g.len() == 4
                && g.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())));
            assert!(!pw.contains(['l', 'o', 'i', '0', '1']), "{pw}");
        }
    }
}
