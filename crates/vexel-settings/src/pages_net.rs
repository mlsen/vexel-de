use vexel_protocol::sys::network::NetworkSnapshot;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetTextField {
    WifiPassword,
    Ip4Addr,
    Ip4Gateway,
    Ip4Dns,
}

#[derive(Debug, Clone, Default)]
pub struct NetPageState {
    pub snapshot: NetworkSnapshot,
    pub loading: bool,
    pub pw_ssid: Option<String>,
    pub pw_text: String,
    pub pw_reveal: bool,
    pub edit_uuid: Option<String>,
    pub edit_name: String,
    pub edit_manual: bool,
    pub edit_addr: String,
    pub edit_gateway: String,
    pub edit_dns: String,
    pub focused_field: Option<NetTextField>,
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

        // Header + Action buttons
        let title = vexel_i18n::t("settings.network.title");
        text.draw_text(
            canvas,
            &title,
            x as i32,
            y as i32,
            (w - 310.0 * s).max(120.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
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
        self.draw_pill_btn(
            canvas, text, s, x + w - 98.0 * s, y, 98.0 * s, 28.0 * s, &scan_lbl,
            false, st.hovered == Some(&scan_hit), c_surface, c_border, c_accent, c_accent_txt,
            c_text, ui_font, scan_hit,
        );

        let wifi_hit = SettingsHit::ToggleWifi;
        let wifi_lbl = if snap.wifi_enabled {
            vexel_i18n::t("settings.network.wifi_on")
        } else {
            vexel_i18n::t("settings.network.wifi_off")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 208.0 * s, y, 102.0 * s, 28.0 * s, &wifi_lbl,
            snap.wifi_enabled, st.hovered == Some(&wifi_hit), c_surface, c_border, c_accent,
            c_accent_txt, c_text, ui_font, wifi_hit,
        );

        let hs_hit = SettingsHit::NetToggleHotspot;
        let hs_lbl = if snap.hotspot_active {
            vexel_i18n::t("settings.network.hotspot_on")
        } else {
            vexel_i18n::t("settings.network.hotspot_off")
        };
        self.draw_pill_btn(
            canvas, text, s, x + w - 314.0 * s, y, 98.0 * s, 28.0 * s, &hs_lbl,
            snap.hotspot_active, st.hovered == Some(&hs_hit), c_surface, c_border, c_ok,
            Color::rgba(15, 18, 24, 255), c_text, ui_font, hs_hit,
        );

        let mut cy = y + 40.0 * s;

        if !snap.available && !net.loading {
            let nh = 74.0 * s;
            canvas.fill_rounded_rect(x, cy, w, nh, 8.0 * s, c_surface);
            canvas.stroke_rounded_rect(x, cy, w, nh, 8.0 * s, 1.0, c_border);
            let msg = vexel_i18n::t("settings.network.nm_unavailable");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (cy + 24.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (24.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.track_bottom(cy + nh);
            return;
        }

        // Card 1: Active Network Interfaces
        let dev_count = snap.devices.len().max(1);
        let c1_h = (44.0 + dev_count as f32 * 52.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c1_h, 8.0 * s, 1.0, c_border);

        let c1_hdr = vexel_i18n::t("settings.network.interfaces_hdr");
        text.draw_text(
            canvas,
            &c1_hdr,
            (x + 14.0 * s) as i32,
            (cy + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut dy = cy + 38.0 * s;
        if snap.devices.is_empty() {
            let none = vexel_i18n::t("settings.network.no_interfaces");
            text.draw_text(
                canvas,
                &none,
                (x + 14.0 * s) as i32,
                (dy + 8.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (20.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for dev in &snap.devices {
                let connected = dev.state.starts_with("connected");
                let row_h = 44.0 * s;
                canvas.fill_rounded_rect(x + 12.0 * s, dy, w - 24.0 * s, row_h, 6.0 * s, c_bg.with_alpha(150));
                canvas.stroke_rounded_rect(
                    x + 12.0 * s,
                    dy,
                    w - 24.0 * s,
                    row_h,
                    6.0 * s,
                    1.0,
                    if connected { c_ok.with_alpha(130) } else { c_border },
                );
                let title_str = if dev.connection.is_empty() {
                    format!("{} ({})", dev.device, dev.kind)
                } else {
                    format!("{}  ·  {} ({})", dev.connection, dev.device, dev.kind)
                };
                text.draw_text_ellipsized(
                    canvas,
                    &title_str,
                    (x + 22.0 * s) as i32,
                    (dy + 4.0 * s) as i32,
                    (w - 150.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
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
                    dev.state.clone()
                } else {
                    meta_parts.join("  ·  ")
                };
                text.draw_text_ellipsized(
                    canvas,
                    &meta,
                    (x + 22.0 * s) as i32,
                    (dy + 22.0 * s) as i32,
                    (w - 150.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        color: if connected { c_ok } else { c_muted },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                if connected {
                    let hit = SettingsHit::NetDisconnectDevice(dev.device.clone());
                    let lbl = vexel_i18n::t("settings.network.disconnect");
                    self.draw_pill_btn(
                        canvas, text, s, x + w - 114.0 * s, dy + 9.0 * s, 92.0 * s, 26.0 * s, &lbl,
                        false, st.hovered == Some(&hit), c_surface, c_border, c_err, c_accent_txt,
                        c_err, ui_font, hit,
                    );
                }
                dy += 52.0 * s;
            }
        }
        self.track_bottom(cy + c1_h);
        cy += c1_h + 14.0 * s;

        // Card 2: Wi-Fi Networks (+ inline password box when connecting to new secured SSID)
        let pw_extra = if net.pw_ssid.is_some() { 94.0 * s } else { 0.0 };
        let wifi_rows = if snap.wifi_enabled {
            snap.wifi_networks.len().clamp(1, 14)
        } else {
            1
        };
        let c2_h = (46.0 + wifi_rows as f32 * 40.0) * s + pw_extra;
        canvas.fill_rounded_rect(x, cy, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c2_h, 8.0 * s, 1.0, c_border);

        let wifi_hdr = vexel_i18n::tf(
            "settings.network.wifi_list_hdr",
            &[("count", &snap.wifi_networks.len().to_string())],
        );
        text.draw_text(
            canvas,
            &wifi_hdr,
            (x + 14.0 * s) as i32,
            (cy + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut wy = cy + 40.0 * s;

        if let Some(ref target_ssid) = net.pw_ssid {
            let ph = 84.0 * s;
            canvas.fill_rounded_rect(x + 12.0 * s, wy, w - 24.0 * s, ph, 6.0 * s, c_bg);
            canvas.stroke_rounded_rect(x + 12.0 * s, wy, w - 24.0 * s, ph, 6.0 * s, 1.5, c_accent);
            let plbl = vexel_i18n::tf("settings.network.pw_prompt", &[("ssid", target_ssid)]);
            text.draw_text(
                canvas,
                &plbl,
                (x + 22.0 * s) as i32,
                (wy + 8.0 * s) as i32,
                (w - 44.0 * s) as i32,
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
            let field_w = (w - 286.0 * s).max(160.0 * s);
            let field_focused = net.focused_field == Some(NetTextField::WifiPassword);
            let shown = if net.pw_text.is_empty() {
                vexel_i18n::t("settings.network.pw_placeholder")
            } else if net.pw_reveal {
                if field_focused {
                    format!("{}|", net.pw_text)
                } else {
                    net.pw_text.clone()
                }
            } else {
                let dots = "•".repeat(net.pw_text.chars().count());
                if field_focused { format!("{dots}|") } else { dots }
            };
            self.draw_inline_field(
                canvas, text, s, x + 22.0 * s, wy + 36.0 * s, field_w, 32.0 * s, &shown,
                net.pw_text.is_empty(), field_focused, c_surface, c_border, c_accent, c_text,
                c_muted, mono_font, SettingsHit::NetFocusField(NetTextField::WifiPassword),
            );
            let rev_x = x + 30.0 * s + field_w;
            let rev_hit = SettingsHit::NetTogglePwReveal;
            self.draw_pill_btn(
                canvas, text, s, rev_x, wy + 36.0 * s, 56.0 * s, 32.0 * s,
                if net.pw_reveal { "Hide" } else { "Show" },
                false, st.hovered == Some(&rev_hit), c_surface, c_border, c_accent, c_accent_txt,
                c_text_sec, ui_font, rev_hit,
            );
            let conn_hit = SettingsHit::NetPwSubmit;
            let conn_lbl = vexel_i18n::t("settings.network.connect");
            self.draw_pill_btn(
                canvas, text, s, rev_x + 64.0 * s, wy + 36.0 * s, 96.0 * s, 32.0 * s, &conn_lbl,
                true, st.hovered == Some(&conn_hit), c_surface, c_border, c_accent, c_accent_txt,
                c_text, ui_font, conn_hit,
            );
            let can_hit = SettingsHit::NetPwCancel;
            self.draw_pill_btn(
                canvas, text, s, rev_x + 168.0 * s, wy + 36.0 * s, 72.0 * s, 32.0 * s,
                &vexel_i18n::t("common.cancel"),
                false, st.hovered == Some(&can_hit), c_surface, c_border, c_border, c_accent_txt,
                c_text_sec, ui_font, can_hit,
            );
            wy += ph + 10.0 * s;
        }

        if !snap.wifi_enabled {
            let msg = vexel_i18n::t("settings.network.wifi_disabled");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (wy + 6.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else if snap.wifi_networks.is_empty() {
            let msg = vexel_i18n::t("settings.network.no_wifi");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (wy + 6.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for (idx, ap) in snap.wifi_networks.iter().take(14).enumerate() {
                let rh = 34.0 * s;
                if ap.in_use {
                    canvas.fill_rounded_rect(x + 12.0 * s, wy, w - 24.0 * s, rh, 6.0 * s, c_accent.with_alpha(32));
                }
                draw_signal_bars(
                    canvas,
                    x + 20.0 * s,
                    wy + 9.0 * s,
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
                    format!("Open · {}%", ap.signal)
                };
                text.draw_text_ellipsized(
                    canvas,
                    &ap.ssid,
                    (x + 44.0 * s) as i32,
                    (wy + 1.0 * s) as i32,
                    (w - 190.0 * s) as i32,
                    (17.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        bold: ap.in_use,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &sub,
                    (x + 44.0 * s) as i32,
                    (wy + 17.0 * s) as i32,
                    (w - 190.0 * s) as i32,
                    (15.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.0 * s,
                        color: if ap.in_use { c_ok } else { c_muted },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let hit = SettingsHit::NetWifiAction(idx);
                let btn_lbl = if ap.in_use {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_pill_btn(
                    canvas, text, s, x + w - 122.0 * s, wy + 4.0 * s, 100.0 * s, 26.0 * s, &btn_lbl,
                    ap.in_use, st.hovered == Some(&hit), c_surface, c_border,
                    if ap.in_use { c_ok } else { c_accent },
                    if ap.in_use { Color::rgba(15, 18, 24, 255) } else { c_accent_txt },
                    c_text, ui_font, hit,
                );
                wy += 40.0 * s;
            }
        }
        self.track_bottom(cy + c2_h);
        cy += c2_h + 14.0 * s;

        // Card 3: VPN Profiles
        let vpn_rows = snap.vpn_connections.len().max(1);
        let c3_h = (44.0 + vpn_rows as f32 * 38.0) * s;
        canvas.fill_rounded_rect(x, cy, w, c3_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c3_h, 8.0 * s, 1.0, c_border);

        let vpn_hdr = vexel_i18n::tf(
            "settings.network.vpn_hdr",
            &[("count", &snap.vpn_connections.len().to_string())],
        );
        text.draw_text(
            canvas,
            &vpn_hdr,
            (x + 14.0 * s) as i32,
            (cy + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut vy = cy + 38.0 * s;
        if snap.vpn_connections.is_empty() {
            let msg = vexel_i18n::t("settings.network.no_vpn");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (vy + 6.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for vpn in &snap.vpn_connections {
                let lbl = format!("{}  ({})", vpn.name, vpn.kind);
                text.draw_text_ellipsized(
                    canvas,
                    &lbl,
                    (x + 16.0 * s) as i32,
                    (vy + 4.0 * s) as i32,
                    (w - 180.0 * s) as i32,
                    (26.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        bold: vpn.active,
                        color: if vpn.active { c_ok } else { c_text },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let tog_hit = SettingsHit::NetToggleConn(vpn.uuid.clone(), vpn.active);
                let tog_lbl = if vpn.active {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_pill_btn(
                    canvas, text, s, x + w - 154.0 * s, vy + 4.0 * s, 102.0 * s, 26.0 * s, &tog_lbl,
                    vpn.active, st.hovered == Some(&tog_hit), c_surface, c_border,
                    if vpn.active { c_ok } else { c_accent },
                    if vpn.active { Color::rgba(15, 18, 24, 255) } else { c_accent_txt },
                    c_text, ui_font, tog_hit,
                );
                let del_hit = SettingsHit::NetDeleteConn(vpn.uuid.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 44.0 * s, vy + 4.0 * s, 28.0 * s, 26.0 * s, "×",
                    false, st.hovered == Some(&del_hit), c_surface, c_border, c_err, c_accent_txt,
                    c_err, mono_font, del_hit,
                );
                vy += 38.0 * s;
            }
        }
        self.track_bottom(cy + c3_h);
        cy += c3_h + 14.0 * s;

        // Card 4: Saved Connections & Static IPv4/DNS Editor
        let edit_extra = if net.edit_uuid.is_some() { 154.0 * s } else { 0.0 };
        let saved_rows = snap.saved_connections.len().clamp(1, 16);
        let c4_h = (44.0 + saved_rows as f32 * 38.0) * s + edit_extra;
        canvas.fill_rounded_rect(x, cy, w, c4_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cy, w, c4_h, 8.0 * s, 1.0, c_border);

        let saved_hdr = vexel_i18n::tf(
            "settings.network.saved_hdr",
            &[("count", &snap.saved_connections.len().to_string())],
        );
        text.draw_text(
            canvas,
            &saved_hdr,
            (x + 14.0 * s) as i32,
            (cy + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut sy = cy + 38.0 * s;

        // Inline IPv4 / DNS editor when a saved connection is selected
        if net.edit_uuid.is_some() {
            let eh = 142.0 * s;
            canvas.fill_rounded_rect(x + 12.0 * s, sy, w - 24.0 * s, eh, 6.0 * s, c_bg);
            canvas.stroke_rounded_rect(x + 12.0 * s, sy, w - 24.0 * s, eh, 6.0 * s, 1.5, c_accent);

            let ehdr = vexel_i18n::tf("settings.network.ip4_editor_hdr", &[("name", &net.edit_name)]);
            text.draw_text_ellipsized(
                canvas,
                &ehdr,
                (x + 22.0 * s) as i32,
                (sy + 8.0 * s) as i32,
                (w - 260.0 * s).max(120.0 * s) as i32,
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
            let dhcp_hit = SettingsHit::NetEditSetManual(false);
            self.draw_pill_btn(
                canvas, text, s, x + w - 226.0 * s, sy + 6.0 * s, 94.0 * s, 24.0 * s, "DHCP (Auto)",
                !net.edit_manual, st.hovered == Some(&dhcp_hit), c_surface, c_border, c_accent,
                c_accent_txt, c_text, ui_font, dhcp_hit,
            );
            let stat_hit = SettingsHit::NetEditSetManual(true);
            self.draw_pill_btn(
                canvas, text, s, x + w - 124.0 * s, sy + 6.0 * s, 98.0 * s, 24.0 * s,
                &vexel_i18n::t("settings.network.ip4_manual"),
                net.edit_manual, st.hovered == Some(&stat_hit), c_surface, c_border, c_accent,
                c_accent_txt, c_text, ui_font, stat_hit,
            );

            let col_w = ((w - 60.0 * s) / 3.0).max(110.0 * s);
            let fields = [
                (
                    "IPv4 / CIDR",
                    &net.edit_addr,
                    "192.168.1.50/24",
                    NetTextField::Ip4Addr,
                ),
                (
                    "Gateway",
                    &net.edit_gateway,
                    "192.168.1.1",
                    NetTextField::Ip4Gateway,
                ),
                ("DNS", &net.edit_dns, "1.1.1.1,9.9.9.9", NetTextField::Ip4Dns),
            ];
            for (i, (flbl, val, ph, kind)) in fields.into_iter().enumerate() {
                let fx = x + 22.0 * s + (i as f32) * (col_w + 8.0 * s);
                text.draw_text(
                    canvas,
                    flbl,
                    fx as i32,
                    (sy + 38.0 * s) as i32,
                    col_w as i32,
                    (16.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * s,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let focused = net.focused_field == Some(kind);
                let shown = if val.is_empty() {
                    ph.to_string()
                } else if focused {
                    format!("{val}|")
                } else {
                    val.clone()
                };
                self.draw_inline_field(
                    canvas, text, s, fx, sy + 56.0 * s, col_w, 30.0 * s, &shown,
                    val.is_empty(), focused, c_surface, c_border, c_accent, c_text, c_muted,
                    mono_font, SettingsHit::NetFocusField(kind),
                );
            }

            let save_hit = SettingsHit::NetEditSave;
            self.draw_pill_btn(
                canvas, text, s, x + w - 210.0 * s, sy + 100.0 * s, 104.0 * s, 28.0 * s,
                &vexel_i18n::t("common.save"),
                true, st.hovered == Some(&save_hit), c_surface, c_border, c_accent, c_accent_txt,
                c_text, ui_font, save_hit,
            );
            let close_hit = SettingsHit::NetEditClose;
            self.draw_pill_btn(
                canvas, text, s, x + w - 98.0 * s, sy + 100.0 * s, 72.0 * s, 28.0 * s,
                &vexel_i18n::t("common.close"),
                false, st.hovered == Some(&close_hit), c_surface, c_border, c_border, c_accent_txt,
                c_text_sec, ui_font, close_hit,
            );
            sy += eh + 10.0 * s;
        }

        if snap.saved_connections.is_empty() {
            let msg = vexel_i18n::t("settings.network.no_saved");
            text.draw_text(
                canvas,
                &msg,
                (x + 14.0 * s) as i32,
                (sy + 6.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for conn in snap.saved_connections.iter().take(16) {
                let kind_short = match conn.kind.as_str() {
                    "802-11-wireless" => "Wi-Fi",
                    "802-3-ethernet" => "LAN",
                    other => other,
                };
                let lbl = format!("{}  ·  {}", conn.name, kind_short);
                text.draw_text_ellipsized(
                    canvas,
                    &lbl,
                    (x + 16.0 * s) as i32,
                    (sy + 4.0 * s) as i32,
                    (w - 310.0 * s).max(100.0 * s) as i32,
                    (26.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
                        bold: conn.active,
                        color: if conn.active { c_ok } else { c_text },
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let auto_hit = SettingsHit::NetToggleAutoconnect(conn.uuid.clone(), !conn.autoconnect);
                self.draw_pill_btn(
                    canvas, text, s, x + w - 294.0 * s, sy + 4.0 * s, 74.0 * s, 26.0 * s, "Auto",
                    conn.autoconnect, st.hovered == Some(&auto_hit), c_surface, c_border, c_accent,
                    c_accent_txt, c_text_sec, ui_font, auto_hit,
                );
                let ip_hit = SettingsHit::NetEditConn(conn.uuid.clone(), conn.name.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 212.0 * s, sy + 4.0 * s, 68.0 * s, 26.0 * s, "IP / DNS",
                    net.edit_uuid.as_deref() == Some(conn.uuid.as_str()),
                    st.hovered == Some(&ip_hit), c_surface, c_border, c_accent, c_accent_txt,
                    c_text_sec, mono_font, ip_hit,
                );
                let tog_hit = SettingsHit::NetToggleConn(conn.uuid.clone(), conn.active);
                let tog_lbl = if conn.active {
                    vexel_i18n::t("settings.network.disconnect")
                } else {
                    vexel_i18n::t("settings.network.connect")
                };
                self.draw_pill_btn(
                    canvas, text, s, x + w - 136.0 * s, sy + 4.0 * s, 84.0 * s, 26.0 * s, &tog_lbl,
                    conn.active, st.hovered == Some(&tog_hit), c_surface, c_border,
                    if conn.active { c_ok } else { c_accent },
                    if conn.active { Color::rgba(15, 18, 24, 255) } else { c_accent_txt },
                    c_text, ui_font, tog_hit,
                );
                let del_hit = SettingsHit::NetDeleteConn(conn.uuid.clone());
                self.draw_pill_btn(
                    canvas, text, s, x + w - 44.0 * s, sy + 4.0 * s, 28.0 * s, 26.0 * s, "×",
                    false, st.hovered == Some(&del_hit), c_surface, c_border, c_err, c_accent_txt,
                    c_err, mono_font, del_hit,
                );
                sy += 38.0 * s;
            }
        }
        self.track_bottom(cy + c4_h);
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
        canvas.fill_rounded_rect(x, y, w, h, 6.0 * s, bg);
        canvas.stroke_rounded_rect(
            x,
            y,
            w,
            h,
            6.0 * s,
            if focused { 1.5 } else { 1.0 },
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
