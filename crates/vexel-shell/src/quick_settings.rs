use vexel_protocol::sys::audio::AudioSnapshot;
use vexel_protocol::sys::bluetooth::BluetoothSnapshot;
use vexel_protocol::sys::network::{NetworkSnapshot, WifiKeyKind};
use vexel_protocol::sys::power::PowerProfile;
use vexel_protocol::{Appearance, Theme};
use vexel_ui::{ui_layout_scale, Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::notifications::{
    draw_action_buttons, NotificationItem, Urgency, BODY_LINE_SPACING, BUTTONS_PER_ROW, BUTTON_H,
};
use crate::system::{NetKind, SystemStatus};
use crate::taskbar::HitRect;

pub const QS_WIDTH: u32 = 424;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickSettingsView {
    Main,
    Network,
    Bluetooth,
    Audio,
}

/// Height of one notification row and the gap below it (layout units).
const NOTIF_ROW_H: f32 = 48.0;
const NOTIF_ROW_GAP: f32 = 6.0;
/// Rows the panel makes room for when the screen is tall enough.
const NOTIF_ROWS_WANTED: f32 = 3.0;

/// Height of a row of the notification list and of the texts in it (pixels, the texts only
/// for a notification shown in full).
struct NotifRow {
    h: i32,
    sum_h: i32,
    sub_h: i32,
}

/// What stands below the summary.
fn notification_text(item: &NotificationItem) -> &str {
    if item.body.is_empty() {
        &item.app_name
    } else {
        &item.body
    }
}

/// Which optional parts of the main view are shown. On a short screen the ones that are also
/// reachable elsewhere give way, so that the notifications below them stay usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MainSections {
    scale: bool,
    power: bool,
    media: bool,
}

impl MainSections {
    /// The sections that leave room for at least one notification in a panel of `panel_h`
    /// logical pixels.
    fn fitting(sys: &SystemStatus, panel_h: f32) -> Self {
        let mut sections = Self {
            scale: true,
            power: sys.power_profile.is_some(),
            media: sys.media.is_some(),
        };
        let fits = |s: &Self| {
            (s.height_above_list(sys) + NOTIF_ROW_H) * vexel_ui::UI_LAYOUT_SCALE <= panel_h + 1.0
        };
        for drop in [
            |s: &mut Self| s.scale = false,
            |s: &mut Self| s.power = false,
            |s: &mut Self| s.media = false,
        ] {
            if fits(&sections) {
                break;
            }
            drop(&mut sections);
        }
        sections
    }

    /// Everything but the notification list, in layout units (mirrors `render`).
    fn height_above_list(self, sys: &SystemStatus) -> f32 {
        // Paddings, header, toggle tiles, volume, divider and the list's title.
        // The last 6 are for the parts being rounded to whole pixels one by one.
        let mut h = 28.0 + 34.0 + 120.0 + 56.0 + 10.0 + 26.0 + 6.0;
        h += if sys.bluetooth.available || sys.battery.is_some() {
            64.0
        } else {
            4.0
        };
        if sys.brightness_pct.is_some() {
            h += 56.0;
        }
        if self.media {
            h += 60.0;
        }
        if self.power {
            h += 56.0;
        }
        if self.scale {
            h += 61.0;
        }
        h
    }
}

/// Height of the panel for the current hardware, at most `max_h` logical pixels (the room
/// above the taskbar).
pub fn quick_settings_height(sys: &SystemStatus, max_h: u32) -> u32 {
    let list = NOTIF_ROWS_WANTED * (NOTIF_ROW_H + NOTIF_ROW_GAP) - NOTIF_ROW_GAP;
    let sections = MainSections::fitting(sys, max_h as f32);
    let wanted = (sections.height_above_list(sys) + list) * vexel_ui::UI_LAYOUT_SCALE;
    (wanted.ceil() as u32).min(max_h)
}

#[derive(Debug, Clone, PartialEq)]
pub enum QuickSettingsHit {
    Close,
    BackToMain,
    OpenSubView(QuickSettingsView),
    OpenSettings,
    OpenSettingsPage(&'static str),
    ToggleMute,
    ToggleWifi,
    ToggleDnd,
    ToggleNightLight,
    ToggleBluetooth,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    VolumeSlider,
    BrightnessSlider,
    SetScale(u32), // scale * 100 (e.g. 125 -> 1.25)
    SetPowerProfile(PowerProfile),
    ClearNotifications,
    /// Click on a notification that has an action (runs it, then removes the entry).
    ActivateNotification(u32),
    /// One of the buttons of an opened notification (see [`NotificationItem::button_labels`]).
    NotificationAction(u32, usize),
    /// Shows the whole notification, or only its first line again.
    ToggleNotification(u32),
    DismissNotification(u32),
    // Network sub-view
    NetRescan,
    NetConnectWifi(usize), // index into net_snapshot.wifi_networks
    NetDisconnectDevice(String),
    NetToggleVpn(String, bool), // (uuid, currently_active)
    NetPwSubmit,
    NetPwCancel,
    NetPwToggleReveal,
    // Bluetooth sub-view
    BtRescan,
    BtDeviceAction(usize),
    // Audio sub-view
    AudioRefresh,
    AudioSelectSink(String),
    AudioSelectSource(String),
    AudioToggleMicMute,
}

pub struct QuickSettingsState {
    pub view: QuickSettingsView,
    pub hovered: Option<QuickSettingsHit>,
    pub dragging_volume: bool,
    pub dragging_brightness: bool,
    /// Notification list offset and its limit from the last render, in logical pixels.
    pub notif_scroll: f64,
    notif_scroll_max: f64,
    /// Notifications shown in full.
    expanded_notifs: Vec<u32>,
    /// First shown row of the Wi-Fi / Bluetooth list and its limit from the last render.
    pub sub_scroll: usize,
    sub_scroll_max: usize,
    /// The panel before the notification rows were drawn: whatever they paint outside of
    /// their list is put back from here.
    list_backdrop: Option<Canvas>,
    pub slider_rect: Option<HitRect>,
    pub brightness_slider_rect: Option<HitRect>,
    pub notif_area_rect: Option<HitRect>,
    pub hit_zones: Vec<(HitRect, QuickSettingsHit)>,
    pub render_scale: f32,
    // Network sub-view state
    pub net_snapshot: NetworkSnapshot,
    pub net_loading: bool,
    pub net_status_msg: Option<(bool, String)>,
    pub net_pw_ssid: Option<String>,
    pub net_pw_input: String,
    pub net_pw_reveal: bool,
    /// Connecting to `net_pw_ssid` just failed, which is why the password is asked for.
    net_pw_retry: bool,
    // Bluetooth sub-view state
    pub bt_snapshot: BluetoothSnapshot,
    pub bt_loading: bool,
    pub bt_status_msg: Option<(bool, String)>,
    // Audio sub-view state
    pub audio_snapshot: AudioSnapshot,
    pub audio_loading: bool,
}

impl QuickSettingsState {
    pub fn new() -> Self {
        Self {
            view: QuickSettingsView::Main,
            hovered: None,
            dragging_volume: false,
            dragging_brightness: false,
            notif_scroll: 0.0,
            notif_scroll_max: 0.0,
            expanded_notifs: Vec::new(),
            sub_scroll: 0,
            sub_scroll_max: 0,
            list_backdrop: None,
            slider_rect: None,
            brightness_slider_rect: None,
            notif_area_rect: None,
            hit_zones: Vec::new(),
            render_scale: 2.0,
            net_snapshot: NetworkSnapshot::default(),
            net_loading: false,
            net_status_msg: None,
            net_pw_ssid: None,
            net_pw_input: String::new(),
            net_pw_reveal: false,
            net_pw_retry: false,
            bt_snapshot: BluetoothSnapshot::default(),
            bt_loading: false,
            bt_status_msg: None,
            audio_snapshot: AudioSnapshot::default(),
            audio_loading: false,
        }
    }

    /// Opens the password field for `ssid`.
    pub fn ask_wifi_password(&mut self, ssid: String, retry: bool) {
        self.net_pw_ssid = Some(ssid);
        self.net_pw_input.clear();
        self.net_pw_reveal = false;
        self.net_pw_retry = retry;
    }

    /// Connecting to `ssid` failed. The password may have been changed on the router, so ask
    /// for it, unless the network takes none or the user is doing something else by now.
    pub fn ask_wifi_password_after_failure(&mut self, ssid: &str) {
        let takes_key = self.net_snapshot.wifi_networks.iter().any(|ap| {
            ap.ssid == ssid && matches!(WifiKeyKind::from_security(&ap.security), Ok(Some(_)))
        });
        if takes_key && self.net_pw_ssid.is_none() && self.view == QuickSettingsView::Network {
            self.ask_wifi_password(ssid.to_string(), true);
        }
    }

    /// Scrolls the Wi-Fi / Bluetooth list by `delta` rows.
    pub fn scroll_sublist(&mut self, delta: isize) {
        self.sub_scroll = self
            .sub_scroll
            .saturating_add_signed(delta)
            .min(self.sub_scroll_max);
    }

    pub fn toggle_notification(&mut self, id: u32) {
        let before = self.expanded_notifs.len();
        self.expanded_notifs.retain(|n| *n != id);
        if self.expanded_notifs.len() == before {
            self.expanded_notifs.push(id);
        }
    }

    /// Scrolls the notification list by `delta` logical pixels.
    pub fn scroll_notifications(&mut self, delta: f64) {
        self.notif_scroll = (self.notif_scroll + delta).clamp(0.0, self.notif_scroll_max);
    }

    pub fn is_over_notifications(&self, px: f64, py: f64) -> bool {
        self.notif_area_rect
            .map(|r| r.contains(px * self.render_scale as f64, py * self.render_scale as f64))
            .unwrap_or(false)
    }

    pub fn hit_test(&self, px: f64, py: f64) -> Option<QuickSettingsHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in &self.hit_zones {
            if rect.contains(px * s, py * s) {
                return Some(hit.clone());
            }
        }
        None
    }

    pub fn volume_pct_from_x(&self, px: f64) -> Option<u8> {
        let rect = self.slider_rect?;
        let sx = px * (self.render_scale as f64);
        let frac = ((sx - rect.x as f64) / (rect.w.max(1) as f64)).clamp(0.0, 1.0);
        Some((frac * 100.0).round() as u8)
    }

    pub fn brightness_pct_from_x(&self, px: f64) -> Option<u8> {
        let rect = self.brightness_slider_rect?;
        let sx = px * (self.render_scale as f64);
        let frac = ((sx - rect.x as f64) / (rect.w.max(1) as f64)).clamp(0.0, 1.0);
        Some((frac * 100.0).round().clamp(5.0, 100.0) as u8)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        sys: &SystemStatus,
        dnd: bool,
        night_light_enabled: bool,
        night_light_temp_k: u32,
        notifications: &[NotificationItem],
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.slider_rect = None;
        self.brightness_slider_rect = None;
        self.sub_scroll_max = 0;
        self.render_scale = buf_scale;

        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let s = ui_layout_scale(buf_scale);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 252));
        let card_raw = Color::from_hex_or(&theme.colors.titlebar, Color::rgba(20, 23, 31, 255));
        let card = if is_fluent {
            card_raw.with_alpha(196)
        } else {
            card_raw
        };
        let border = if is_fluent {
            Color::rgba(158, 184, 236, 62)
        } else {
            Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
        let err = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));

        let hover_bg = if theme.meta.appearance == Appearance::Light {
            Color::rgba(15, 23, 42, 16)
        } else if is_fluent {
            Color::rgba(160, 186, 240, 28)
        } else {
            Color::rgba(255, 255, 255, 18)
        };
        let panel_bg = bg.with_alpha(if is_fluent { 222 } else { 248 });

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let title_sz = (theme.typography.base_size * s * 1.02).clamp(12.0, 42.0);
        let body_sz = (theme.typography.base_size * s * 0.90).clamp(11.0, 36.0);
        let small_sz = (theme.typography.base_size * s * 0.78).clamp(9.5, 32.0);

        let radius = (theme.geometry.popover_radius.max(6) as f32) * s;
        let tile_r = (5.0 * s).clamp(4.0, 10.0);
        let pad = (14.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;

        // Outer shell card
        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, panel_bg);
        canvas.stroke_rounded_rect(
            0.0,
            0.0,
            w as f32,
            h as f32,
            radius,
            (1.0 * s).max(1.0),
            border,
        );

        if self.view == QuickSettingsView::Network {
            self.render_network_subview(
                canvas, text, theme, sys, w, h, s, pad, gap, tile_r, card, border, accent,
                accent_txt, err, text_pri, text_sec, text_mut, hover_bg, &ui_font, &mono_font,
                title_sz, body_sz, small_sz,
            );
            return;
        }
        if self.view == QuickSettingsView::Bluetooth {
            self.render_bluetooth_subview(
                canvas, text, theme, sys, w, h, s, pad, tile_r, card, border, accent, accent_txt,
                err, text_pri, text_sec, text_mut, hover_bg, &ui_font, &mono_font, title_sz,
                body_sz, small_sz,
            );
            return;
        }
        if self.view == QuickSettingsView::Audio {
            self.render_audio_subview(
                canvas, text, theme, w, h, s, pad, tile_r, card, border, accent, text_pri,
                text_sec, text_mut, hover_bg, &ui_font, &mono_font, title_sz, body_sz, small_sz,
            );
            return;
        }

        let sections = MainSections::fitting(sys, h as f32 / buf_scale);
        let mut y = pad;

        // 1. Header
        let hdr_h = (24.0 * s).round() as i32;
        let settings_w = (82.0 * s).round() as i32;
        let close_w = (24.0 * s).round() as i32;
        let qs_title = vexel_i18n::t("shell.quick_settings.title");
        text.draw_text_ellipsized(
            canvas,
            &qs_title,
            pad,
            y,
            (w - pad * 2 - close_w - settings_w - (12.0 * s).round() as i32).max(40),
            hdr_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        let settings_rect = HitRect {
            x: w - pad - close_w - (6.0 * s).round() as i32 - settings_w,
            y,
            w: settings_w,
            h: hdr_h,
        };
        canvas.fill_rounded_rect(
            settings_rect.x as f32,
            settings_rect.y as f32,
            settings_rect.w as f32,
            settings_rect.h as f32,
            tile_r,
            if self.hovered == Some(QuickSettingsHit::OpenSettings) {
                accent.with_alpha(72)
            } else {
                card
            },
        );
        let settings_short = vexel_i18n::t("shell.quick_settings.settings_short");
        text.draw_text(
            canvas,
            &settings_short,
            settings_rect.x,
            settings_rect.y,
            settings_rect.w,
            settings_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: (body_sz * 0.92).max(10.0),
                bold: true,
                color: if self.hovered == Some(QuickSettingsHit::OpenSettings) {
                    text_pri
                } else {
                    text_sec
                },
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((settings_rect, QuickSettingsHit::OpenSettings));

        let close_rect = HitRect {
            x: w - pad - close_w,
            y,
            w: close_w,
            h: hdr_h,
        };
        if self.hovered == Some(QuickSettingsHit::Close) {
            canvas.fill_rounded_rect(
                close_rect.x as f32,
                close_rect.y as f32,
                close_rect.w as f32,
                close_rect.h as f32,
                tile_r,
                hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "×",
            close_rect.x,
            close_rect.y,
            close_rect.w,
            close_rect.h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: title_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((close_rect, QuickSettingsHit::Close));
        y += hdr_h + (10.0 * s).round() as i32;

        // 2. 2x2 Quick Toggle Tiles
        let inner_w = w - pad * 2;
        let tile_w = (inner_w - gap) / 2;
        let tile_h = (52.0 * s).round() as i32;

        let audio_sub = if sys.muted {
            vexel_i18n::t("shell.quick_settings.muted")
        } else {
            vexel_i18n::tf(
                "shell.quick_settings.volume_active",
                &[("pct", &sys.volume_pct.to_string())],
            )
        };
        let net_title = match sys.net_kind {
            NetKind::Wifi => vexel_i18n::t("shell.quick_settings.wifi"),
            NetKind::Ethernet => vexel_i18n::t("shell.quick_settings.ethernet"),
            NetKind::Offline => vexel_i18n::t("shell.quick_settings.network"),
        };
        let net_sub = if sys.net_kind == NetKind::Offline {
            vexel_i18n::t("shell.quick_settings.offline")
        } else {
            sys.net_label.clone()
        };
        let tiles: [(
            QuickSettingsHit,
            Option<QuickSettingsHit>,
            String,
            String,
            bool,
        ); 4] = [
            (
                QuickSettingsHit::ToggleMute,
                Some(QuickSettingsHit::OpenSubView(QuickSettingsView::Audio)),
                vexel_i18n::t("shell.quick_settings.audio"),
                audio_sub,
                !sys.muted,
            ),
            (
                QuickSettingsHit::ToggleWifi,
                Some(QuickSettingsHit::OpenSubView(QuickSettingsView::Network)),
                net_title,
                net_sub,
                sys.net_kind != NetKind::Offline,
            ),
            (
                QuickSettingsHit::ToggleDnd,
                None,
                vexel_i18n::t("shell.quick_settings.dnd"),
                if dnd {
                    vexel_i18n::t("shell.quick_settings.dnd_on")
                } else {
                    vexel_i18n::t("shell.quick_settings.dnd_off")
                },
                dnd,
            ),
            (
                QuickSettingsHit::ToggleNightLight,
                None,
                vexel_i18n::t("shell.quick_settings.night_light"),
                if night_light_enabled {
                    vexel_i18n::tf(
                        "shell.quick_settings.night_light_on",
                        &[("temp", &night_light_temp_k.to_string())],
                    )
                } else {
                    vexel_i18n::t("shell.quick_settings.night_light_off")
                },
                night_light_enabled,
            ),
        ];

        for (idx, (hit, sub_hit, label, sub, active)) in tiles.into_iter().enumerate() {
            let col = (idx % 2) as i32;
            let row = (idx / 2) as i32;
            let rect = HitRect {
                x: pad + col * (tile_w + gap),
                y: y + row * (tile_h + gap),
                w: tile_w,
                h: tile_h,
            };
            let chev_w = if sub_hit.is_some() {
                (32.0 * s).round() as i32
            } else {
                0
            };
            let main_rect = HitRect {
                x: rect.x,
                y: rect.y,
                w: rect.w - chev_w,
                h: rect.h,
            };
            let chev_rect = HitRect {
                x: rect.x + rect.w - chev_w,
                y: rect.y,
                w: chev_w,
                h: rect.h,
            };
            let main_hovered = self.hovered.as_ref() == Some(&hit);
            let chev_hovered = sub_hit.is_some() && self.hovered == sub_hit;
            let tile_bg = if active {
                if main_hovered || chev_hovered {
                    accent.with_alpha(230)
                } else {
                    accent
                }
            } else if main_hovered {
                hover_bg
            } else {
                card
            };
            let fg_pri = if active { accent_txt } else { text_pri };
            let fg_sec = if active {
                accent_txt.with_alpha(210)
            } else {
                text_sec
            };

            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                tile_r,
                tile_bg,
            );
            if chev_hovered && !active {
                canvas.fill_rounded_rect(
                    chev_rect.x as f32,
                    chev_rect.y as f32,
                    chev_rect.w as f32,
                    chev_rect.h as f32,
                    tile_r,
                    hover_bg,
                );
            }
            if !active {
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    (1.0 * s).max(1.0),
                    border,
                );
            }

            let tpad = (10.0 * s).round() as i32;
            let text_max_w = (main_rect.w - tpad - (4.0 * s).round() as i32).max(24);
            text.draw_text_ellipsized(
                canvas,
                &label,
                rect.x + tpad,
                rect.y + (7.0 * s).round() as i32,
                text_max_w,
                (20.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: true,
                    color: fg_pri,
                    align: TextAlign::Left,
                },
            );
            text.draw_text_ellipsized(
                canvas,
                &sub,
                rect.x + tpad,
                rect.y + (27.0 * s).round() as i32,
                text_max_w,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: false,
                    color: fg_sec,
                    align: TextAlign::Left,
                },
            );
            if let Some(sh) = sub_hit {
                let div_col = if active {
                    accent_txt.with_alpha(70)
                } else {
                    border
                };
                canvas.fill_rect(
                    chev_rect.x as f32,
                    (chev_rect.y + (10.0 * s).round() as i32) as f32,
                    (1.0 * s).max(1.0),
                    (chev_rect.h - (20.0 * s).round() as i32).max(8) as f32,
                    div_col,
                );
                text.draw_text(
                    canvas,
                    "›",
                    chev_rect.x,
                    chev_rect.y,
                    chev_rect.w,
                    chev_rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: title_sz,
                        bold: true,
                        color: fg_pri,
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((chev_rect, sh));
            }
            self.hit_zones.push((main_rect, hit));
        }

        y += tile_h * 2 + gap * 2;

        // 2b. Optional Laptop Row: Bluetooth Toggle (with sub-view chevron) + Battery Status Card
        struct ExtraTile {
            hit: Option<QuickSettingsHit>,
            sub_hit: Option<QuickSettingsHit>,
            label: String,
            sub: String,
            active: bool,
            warn_low: bool,
        }
        let mut extra_tiles: Vec<ExtraTile> = Vec::new();
        if sys.bluetooth.available {
            let bt_sub = if sys.bluetooth.powered {
                sys.bluetooth
                    .connected_name
                    .clone()
                    .unwrap_or_else(|| vexel_i18n::t("shell.quick_settings.bt_on"))
            } else {
                vexel_i18n::t("shell.quick_settings.bt_off")
            };
            extra_tiles.push(ExtraTile {
                hit: Some(QuickSettingsHit::ToggleBluetooth),
                sub_hit: Some(QuickSettingsHit::OpenSubView(QuickSettingsView::Bluetooth)),
                label: vexel_i18n::t("shell.quick_settings.bluetooth"),
                sub: bt_sub,
                active: sys.bluetooth.powered,
                warn_low: false,
            });
        }
        if let Some(ref bat) = sys.battery {
            let bat_sub = if bat.charging {
                vexel_i18n::tf(
                    "shell.quick_settings.bat_charging",
                    &[("pct", &bat.percent.to_string())],
                )
            } else if bat.full {
                vexel_i18n::tf(
                    "shell.quick_settings.bat_full",
                    &[("pct", &bat.percent.to_string())],
                )
            } else {
                vexel_i18n::tf(
                    "shell.quick_settings.bat_discharging",
                    &[("pct", &bat.percent.to_string())],
                )
            };
            let is_low = !bat.charging && bat.percent <= 20;
            extra_tiles.push(ExtraTile {
                hit: Some(QuickSettingsHit::OpenSettingsPage("power")),
                sub_hit: None,
                label: vexel_i18n::t("shell.quick_settings.battery"),
                sub: bat_sub,
                active: bat.charging,
                warn_low: is_low,
            });
        }
        if !extra_tiles.is_empty() {
            let cols = extra_tiles.len() as i32;
            let e_tile_w = (inner_w - gap * (cols - 1)) / cols;
            let tpad = (10.0 * s).round() as i32;
            for (idx, tile) in extra_tiles.into_iter().enumerate() {
                let ExtraTile {
                    hit: hit_opt,
                    sub_hit,
                    label,
                    sub,
                    active,
                    warn_low,
                } = tile;
                let rect = HitRect {
                    x: pad + (idx as i32) * (e_tile_w + gap),
                    y,
                    w: e_tile_w,
                    h: tile_h,
                };
                let chev_w = if sub_hit.is_some() {
                    (32.0 * s).round() as i32
                } else {
                    0
                };
                let main_rect = HitRect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w - chev_w,
                    h: rect.h,
                };
                let chev_rect = HitRect {
                    x: rect.x + rect.w - chev_w,
                    y: rect.y,
                    w: chev_w,
                    h: rect.h,
                };
                let hovered = hit_opt.is_some() && self.hovered == hit_opt;
                let chev_hov = sub_hit.is_some() && self.hovered == sub_hit;
                let tile_bg = if warn_low {
                    err.with_alpha(48)
                } else if active {
                    if hovered || chev_hov {
                        accent.with_alpha(230)
                    } else {
                        accent
                    }
                } else if hovered {
                    hover_bg
                } else {
                    card
                };
                let fg_pri = if active && !warn_low {
                    accent_txt
                } else {
                    text_pri
                };
                let fg_sec = if warn_low {
                    err
                } else if active {
                    accent_txt.with_alpha(210)
                } else {
                    text_sec
                };
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    tile_bg,
                );
                if chev_hov && !active {
                    canvas.fill_rounded_rect(
                        chev_rect.x as f32,
                        chev_rect.y as f32,
                        chev_rect.w as f32,
                        chev_rect.h as f32,
                        tile_r,
                        hover_bg,
                    );
                }
                if !active || warn_low {
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        tile_r,
                        (1.0 * s).max(1.0),
                        if warn_low { err } else { border },
                    );
                }
                let txt_w = (main_rect.w - tpad - (4.0 * s).round() as i32).max(24);
                text.draw_text_ellipsized(
                    canvas,
                    &label,
                    rect.x + tpad,
                    rect.y + (7.0 * s).round() as i32,
                    txt_w,
                    (20.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: body_sz,
                        bold: true,
                        color: fg_pri,
                        align: TextAlign::Left,
                    },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &sub,
                    rect.x + tpad,
                    rect.y + (27.0 * s).round() as i32,
                    txt_w,
                    (18.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: false,
                        color: fg_sec,
                        align: TextAlign::Left,
                    },
                );
                if let Some(sh) = sub_hit {
                    let div_col = if active {
                        accent_txt.with_alpha(70)
                    } else {
                        border
                    };
                    canvas.fill_rect(
                        chev_rect.x as f32,
                        (chev_rect.y + (10.0 * s).round() as i32) as f32,
                        (1.0 * s).max(1.0),
                        (chev_rect.h - (20.0 * s).round() as i32).max(8) as f32,
                        div_col,
                    );
                    text.draw_text(
                        canvas,
                        "›",
                        chev_rect.x,
                        chev_rect.y,
                        chev_rect.w,
                        chev_rect.h,
                        TextStyle {
                            font_family: Some(&ui_font),
                            monospace: false,
                            size: title_sz,
                            bold: true,
                            color: fg_pri,
                            align: TextAlign::Center,
                        },
                    );
                    self.hit_zones.push((chev_rect, sh));
                }
                if let Some(hit) = hit_opt {
                    self.hit_zones.push((main_rect, hit));
                }
            }
            y += tile_h + (12.0 * s).round() as i32;
        } else {
            y += (4.0 * s).round() as i32;
        }

        // 3. Volume Slider
        let vol_lbl_h = (18.0 * s).round() as i32;
        let vol_lbl = vexel_i18n::t("shell.quick_settings.volume");
        text.draw_text(
            canvas,
            &vol_lbl,
            pad,
            y,
            inner_w / 2,
            vol_lbl_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        let vol_val = if sys.muted {
            vexel_i18n::tf(
                "shell.quick_settings.volume_muted_pct",
                &[("pct", &sys.volume_pct.to_string())],
            )
        } else {
            format!("{}%", sys.volume_pct)
        };
        text.draw_text(
            canvas,
            &vol_val,
            pad + inner_w / 2,
            y,
            inner_w / 2,
            vol_lbl_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: small_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Right,
            },
        );
        y += vol_lbl_h + (6.0 * s).round() as i32;

        let slider_hit_h = (20.0 * s).round() as i32;
        let slider_rect = HitRect {
            x: pad,
            y,
            w: inner_w,
            h: slider_hit_h,
        };
        let track_h = (6.0 * s).round();
        let track_y = y as f32 + (slider_hit_h as f32 - track_h) * 0.5;
        canvas.fill_rounded_rect(
            slider_rect.x as f32,
            track_y,
            slider_rect.w as f32,
            track_h,
            track_h * 0.5,
            border,
        );
        let frac = (sys.volume_pct as f32 / 100.0).clamp(0.0, 1.0);
        let track_col = if sys.muted { text_mut } else { accent };
        if frac > 0.005 {
            let fill_w = (slider_rect.w as f32 * frac).max(track_h);
            canvas.fill_rounded_rect(
                slider_rect.x as f32,
                track_y,
                fill_w,
                track_h,
                track_h * 0.5,
                track_col,
            );
        }
        let knob_d = (14.0 * s).round();
        let knob_x = (slider_rect.x as f32 + slider_rect.w as f32 * frac - knob_d * 0.5).clamp(
            slider_rect.x as f32,
            (slider_rect.x + slider_rect.w) as f32 - knob_d,
        );
        let knob_y = y as f32 + (slider_hit_h as f32 - knob_d) * 0.5;
        canvas.fill_rounded_rect(knob_x, knob_y, knob_d, knob_d, knob_d * 0.5, accent_txt);
        canvas.stroke_rounded_rect(
            knob_x,
            knob_y,
            knob_d,
            knob_d,
            knob_d * 0.5,
            (1.5 * s).max(1.0),
            track_col,
        );

        self.slider_rect = Some(slider_rect);
        self.hit_zones
            .push((slider_rect, QuickSettingsHit::VolumeSlider));
        y += slider_hit_h + (12.0 * s).round() as i32;

        // 3b. Optional Laptop Backlight Brightness Slider
        if let Some(bright_pct) = sys.brightness_pct {
            let br_lbl = vexel_i18n::t("shell.quick_settings.brightness");
            text.draw_text(
                canvas,
                &br_lbl,
                pad,
                y,
                inner_w / 2,
                vol_lbl_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
            let br_val = format!("{bright_pct}%");
            text.draw_text(
                canvas,
                &br_val,
                pad + inner_w / 2,
                y,
                inner_w / 2,
                vol_lbl_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: small_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Right,
                },
            );
            y += vol_lbl_h + (6.0 * s).round() as i32;

            let br_rect = HitRect {
                x: pad,
                y,
                w: inner_w,
                h: slider_hit_h,
            };
            let br_track_y = y as f32 + (slider_hit_h as f32 - track_h) * 0.5;
            canvas.fill_rounded_rect(
                br_rect.x as f32,
                br_track_y,
                br_rect.w as f32,
                track_h,
                track_h * 0.5,
                border,
            );
            let bfrac = (bright_pct as f32 / 100.0).clamp(0.0, 1.0);
            let bfill_w = (br_rect.w as f32 * bfrac).max(track_h);
            canvas.fill_rounded_rect(
                br_rect.x as f32,
                br_track_y,
                bfill_w,
                track_h,
                track_h * 0.5,
                accent,
            );
            let bknob_x = (br_rect.x as f32 + br_rect.w as f32 * bfrac - knob_d * 0.5)
                .clamp(br_rect.x as f32, (br_rect.x + br_rect.w) as f32 - knob_d);
            let bknob_y = y as f32 + (slider_hit_h as f32 - knob_d) * 0.5;
            canvas.fill_rounded_rect(bknob_x, bknob_y, knob_d, knob_d, knob_d * 0.5, accent_txt);
            canvas.stroke_rounded_rect(
                bknob_x,
                bknob_y,
                knob_d,
                knob_d,
                knob_d * 0.5,
                (1.5 * s).max(1.0),
                accent,
            );

            self.brightness_slider_rect = Some(br_rect);
            self.hit_zones
                .push((br_rect, QuickSettingsHit::BrightnessSlider));
            y += slider_hit_h + (12.0 * s).round() as i32;
        }

        // 3c. Optional MPRIS "Now Playing" Mini-Widget (only shown when a media player is active)
        if let Some(media) = sys.media.as_ref().filter(|_| sections.media) {
            let media_h = (50.0 * s).round() as i32;
            let mcard = HitRect {
                x: pad,
                y,
                w: inner_w,
                h: media_h,
            };
            canvas.fill_rounded_rect(
                mcard.x as f32,
                mcard.y as f32,
                mcard.w as f32,
                mcard.h as f32,
                tile_r,
                card,
            );
            canvas.stroke_rounded_rect(
                mcard.x as f32,
                mcard.y as f32,
                mcard.w as f32,
                mcard.h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                if media.playing {
                    accent.with_alpha(130)
                } else {
                    border
                },
            );

            let btn_s = (28.0 * s).round() as i32;
            let btn_gap = (4.0 * s).round() as i32;
            let controls_w = btn_s * 3 + btn_gap * 2;
            let controls_x = mcard.x + mcard.w - (8.0 * s).round() as i32 - controls_w;
            let btn_y = mcard.y + (mcard.h - btn_s) / 2;

            let text_x = mcard.x + (10.0 * s).round() as i32;
            let text_w = (controls_x - text_x - (8.0 * s).round() as i32).max(40);
            let title_h = (20.0 * s).round() as i32;
            let sub_h = (16.0 * s).round() as i32;
            let title_y = mcard.y + (7.0 * s).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                &media.title,
                text_x,
                title_y,
                text_w,
                title_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let subtitle = if !media.artist.is_empty() && !media.player.is_empty() {
                format!("{} · {}", media.artist, media.player)
            } else if !media.artist.is_empty() {
                media.artist.clone()
            } else {
                media.player.clone()
            };
            text.draw_text_ellipsized(
                canvas,
                &subtitle,
                text_x,
                title_y + title_h,
                text_w,
                sub_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );

            let btns: [(&str, QuickSettingsHit, bool); 3] = [
                ("«", QuickSettingsHit::MediaPrev, false),
                (
                    if media.playing { "||" } else { "▶" },
                    QuickSettingsHit::MediaPlayPause,
                    media.playing,
                ),
                ("»", QuickSettingsHit::MediaNext, false),
            ];
            for (idx, (glyph, hit, is_accent)) in btns.into_iter().enumerate() {
                let bx = controls_x + (idx as i32) * (btn_s + btn_gap);
                let brect = HitRect {
                    x: bx,
                    y: btn_y,
                    w: btn_s,
                    h: btn_s,
                };
                let hov = self.hovered.as_ref() == Some(&hit);
                let bbg = if is_accent {
                    accent
                } else if hov {
                    hover_bg
                } else {
                    panel_bg
                };
                let bfg = if is_accent { accent_txt } else { text_pri };
                canvas.fill_rounded_rect(
                    brect.x as f32,
                    brect.y as f32,
                    brect.w as f32,
                    brect.h as f32,
                    (4.0 * s).clamp(3.0, 8.0),
                    bbg,
                );
                canvas.stroke_rounded_rect(
                    brect.x as f32,
                    brect.y as f32,
                    brect.w as f32,
                    brect.h as f32,
                    (4.0 * s).clamp(3.0, 8.0),
                    (1.0 * s).max(1.0),
                    if is_accent || hov { accent } else { border },
                );
                text.draw_text(
                    canvas,
                    glyph,
                    brect.x,
                    brect.y,
                    brect.w,
                    brect.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: small_sz,
                        bold: true,
                        color: bfg,
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((brect, hit));
            }

            y += media_h + (10.0 * s).round() as i32;
        }

        // 3d. Optional Power Profile Strip (Power Saver / Balanced / Performance)
        if let Some(cur_prof) = sys.power_profile.filter(|_| sections.power) {
            let pp_lbl = vexel_i18n::t("shell.quick_settings.power_profile");
            text.draw_text(
                canvas,
                &pp_lbl,
                pad,
                y,
                inner_w - (80.0 * s).round() as i32,
                vol_lbl_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
            let p_link_rect = HitRect {
                x: pad + inner_w - (78.0 * s).round() as i32,
                y: y - (1.0 * s).round() as i32,
                w: (78.0 * s).round() as i32,
                h: vol_lbl_h + (2.0 * s).round() as i32,
            };
            let p_link_hit = QuickSettingsHit::OpenSettingsPage("power");
            text.draw_text(
                canvas,
                &vexel_i18n::t("shell.quick_settings.power_more"),
                p_link_rect.x,
                p_link_rect.y,
                p_link_rect.w,
                p_link_rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: false,
                    color: accent,
                    align: TextAlign::Right,
                },
            );
            self.hit_zones.push((p_link_rect, p_link_hit));
            y += vol_lbl_h + (4.0 * s).round() as i32;

            let profs = [
                (
                    PowerProfile::PowerSaver,
                    vexel_i18n::t("shell.quick_settings.pp_saver"),
                ),
                (
                    PowerProfile::Balanced,
                    vexel_i18n::t("shell.quick_settings.pp_balanced"),
                ),
                (
                    PowerProfile::Performance,
                    vexel_i18n::t("shell.quick_settings.pp_perf"),
                ),
            ];
            let pgap = (5.0 * s).round() as i32;
            let pw = (inner_w - pgap * 2) / 3;
            let ph = (24.0 * s).round() as i32;
            for (i, (prof, lbl)) in profs.into_iter().enumerate() {
                let rect = HitRect {
                    x: pad + (i as i32) * (pw + pgap),
                    y,
                    w: pw,
                    h: ph,
                };
                let hit = QuickSettingsHit::SetPowerProfile(prof);
                let active = cur_prof == prof;
                let hov = self.hovered.as_ref() == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    if active {
                        accent
                    } else if hov {
                        hover_bg
                    } else {
                        card
                    },
                );
                if !active {
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        tile_r,
                        (1.0 * s).max(1.0),
                        border,
                    );
                }
                text.draw_text(
                    canvas,
                    &lbl,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: (small_sz * 0.94).max(9.0),
                        bold: active,
                        color: if active { accent_txt } else { text_pri },
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((rect, hit));
            }
            y += ph + (10.0 * s).round() as i32;
        }

        // 4. Live UI Scale Pills (also in the display settings, so the first to give way)
        if sections.scale {
            let scale_lbl = vexel_i18n::t("shell.quick_settings.scale");
            text.draw_text(
                canvas,
                &scale_lbl,
                pad,
                y,
                inner_w,
                vol_lbl_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
            y += vol_lbl_h + (5.0 * s).round() as i32;

            let scales: &[(u32, &str)] = &[
                (100, "100%"),
                (125, "125%"),
                (150, "150%"),
                (175, "175%"),
                (200, "200%"),
            ];
            let cur_scale_pct = (theme.typography.ui_scale * 100.0).round() as u32;
            let pill_gap = (5.0 * s).round() as i32;
            let pill_w = (inner_w - pill_gap * (scales.len() as i32 - 1)) / scales.len() as i32;
            let pill_h = (26.0 * s).round() as i32;

            for (i, &(pct, lbl)) in scales.iter().enumerate() {
                let rect = HitRect {
                    x: pad + (i as i32) * (pill_w + pill_gap),
                    y,
                    w: pill_w,
                    h: pill_h,
                };
                let hit = QuickSettingsHit::SetScale(pct);
                let active = cur_scale_pct.abs_diff(pct) <= 4;
                let hovered = self.hovered.as_ref() == Some(&hit);
                let bg_c = if active {
                    accent
                } else if hovered {
                    hover_bg
                } else {
                    card
                };
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    bg_c,
                );
                if !active {
                    canvas.stroke_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        tile_r,
                        (1.0 * s).max(1.0),
                        border,
                    );
                }
                text.draw_text(
                    canvas,
                    lbl,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: small_sz,
                        bold: active,
                        color: if active { accent_txt } else { text_pri },
                        align: TextAlign::Center,
                    },
                );
                self.hit_zones.push((rect, hit));
            }
            y += pill_h + (12.0 * s).round() as i32;
        }

        // Divider before Notification Center
        canvas.fill_rect(
            pad as f32,
            y as f32,
            inner_w as f32,
            (1.0 * s).max(1.0),
            border,
        );
        y += (10.0 * s).round() as i32;

        // 6. Notification Center Header + List
        let notif_hdr = vexel_i18n::tf(
            "shell.quick_settings.notifications_header",
            &[("count", &notifications.len().to_string())],
        );
        text.draw_text(
            canvas,
            &notif_hdr,
            pad,
            y,
            inner_w - (84.0 * s).round() as i32,
            vol_lbl_h,
            TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        if !notifications.is_empty() {
            let clr_rect = HitRect {
                x: pad + inner_w - (82.0 * s).round() as i32,
                y: y - (2.0 * s).round() as i32,
                w: (82.0 * s).round() as i32,
                h: vol_lbl_h + (4.0 * s).round() as i32,
            };
            if self.hovered == Some(QuickSettingsHit::ClearNotifications) {
                canvas.fill_rounded_rect(
                    clr_rect.x as f32,
                    clr_rect.y as f32,
                    clr_rect.w as f32,
                    clr_rect.h as f32,
                    tile_r,
                    hover_bg,
                );
            }
            let clr_lbl = vexel_i18n::t("shell.quick_settings.clear_all");
            text.draw_text(
                canvas,
                &clr_lbl,
                clr_rect.x,
                clr_rect.y,
                clr_rect.w,
                clr_rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: false,
                    color: accent,
                    align: TextAlign::Right,
                },
            );
            self.hit_zones
                .push((clr_rect, QuickSettingsHit::ClearNotifications));
        }
        y += vol_lbl_h + (8.0 * s).round() as i32;

        let rem_h = (h - y - pad).max(0);
        self.notif_area_rect = Some(HitRect {
            x: pad,
            y,
            w: inner_w,
            h: rem_h,
        });
        if notifications.is_empty() {
            self.notif_scroll = 0.0;
            let no_notif = vexel_i18n::t("shell.quick_settings.no_notifications");
            text.draw_text(
                canvas,
                &no_notif,
                pad,
                y,
                inner_w,
                rem_h.max((40.0 * s).round() as i32),
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
        } else {
            let row_h = (NOTIF_ROW_H * s).round() as i32;
            let row_gap = (NOTIF_ROW_GAP * s).round() as i32;
            let sum_style = TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: body_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            };
            let sub_style = TextStyle {
                font_family: Some(&ui_font),
                monospace: false,
                size: small_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Left,
            };
            let btn_step = ((BUTTON_H + 5.0) * s).round() as i32;
            // Text widths and the height of every row for cards of a given width.
            let widths = |card_w: i32| {
                (
                    (card_w - (104.0 * s).round() as i32).max(24),
                    (card_w - (22.0 * s).round() as i32).max(24),
                )
            };
            let measure = |text: &mut TextEngine, card_w: i32| -> Vec<NotifRow> {
                let (sum_w, sub_w) = widths(card_w);
                notifications
                    .iter()
                    .map(|item| {
                        if !self.expanded_notifs.contains(&item.id) {
                            return NotifRow {
                                h: row_h,
                                sum_h: 0,
                                sub_h: 0,
                            };
                        }
                        let sum_h =
                            text.measure_wrapped_height(&item.summary, sum_w, 1.25, sum_style);
                        let sub = notification_text(item);
                        let sub_h =
                            text.measure_wrapped_height(sub, sub_w, BODY_LINE_SPACING, sub_style);
                        let btn_rows = item.button_labels().len().div_ceil(BUTTONS_PER_ROW) as i32;
                        let h = (14.0 * s).round() as i32 + sum_h + sub_h + btn_rows * btn_step;
                        NotifRow {
                            h: h.max(row_h),
                            sum_h,
                            sub_h,
                        }
                    })
                    .collect()
            };
            let total =
                |rows: &[NotifRow]| rows.iter().map(|r| r.h + row_gap).sum::<i32>() - row_gap;
            let mut rows = measure(text, inner_w);
            let mut content_h = total(&rows);
            if content_h > rem_h {
                // Room for the scrollbar makes the cards narrower.
                rows = measure(text, (inner_w - (8.0 * s).round() as i32).max(60));
                content_h = total(&rows).max(rem_h + 1);
            }
            self.notif_scroll_max = (content_h - rem_h).max(0) as f64 / buf_scale as f64;
            self.notif_scroll = self.notif_scroll.min(self.notif_scroll_max);
            let has_sb = content_h > rem_h;
            let sb_w = if has_sb { (8.0 * s).round() as i32 } else { 0 };
            let card_w = (inner_w - sb_w).max(60);
            let list_top_y = y;
            let list_bottom_y = y + rem_h;
            let backdrop = if has_sb {
                let mut copy = self
                    .list_backdrop
                    .take()
                    .filter(|c| (c.width(), c.height()) == (canvas.width(), canvas.height()))
                    .or_else(|| Canvas::new(canvas.width(), canvas.height()));
                if let Some(copy) = &mut copy {
                    copy.copy_from(canvas);
                }
                copy
            } else {
                None
            };
            y -= (self.notif_scroll * buf_scale as f64).round() as i32;

            let (sum_w, sub_w) = widths(card_w);
            for (item, row) in notifications.iter().zip(rows) {
                let row_h = row.h;
                if y + row_h <= list_top_y {
                    y += row_h + row_gap;
                    continue;
                }
                if y >= list_bottom_y {
                    break;
                }
                let rect = HitRect {
                    x: pad,
                    y,
                    w: card_w,
                    h: row_h,
                };
                let dismiss_w = (22.0 * s).round() as i32;
                let dismiss_h = (22.0 * s).round() as i32;
                let dismiss_rect = HitRect {
                    x: rect.x + rect.w - dismiss_w - (4.0 * s).round() as i32,
                    y: rect.y + (4.0 * s).round() as i32,
                    w: dismiss_w,
                    h: dismiss_h,
                };
                // Only the `×` dismisses. The row runs the notification's action when it has
                // one; the others open to show what does not fit, as does the arrow.
                let expanded = self.expanded_notifs.contains(&item.id);
                let sub_txt = notification_text(item);
                let labels = item.button_labels();
                let expandable = expanded
                    || !labels.is_empty()
                    || sub_txt.contains('\n')
                    || text.measure_width(&item.summary, sum_style) > sum_w as f32
                    || text.measure_width(sub_txt, sub_style) > sub_w as f32;
                let toggle_rect = HitRect {
                    x: dismiss_rect.x - dismiss_w,
                    ..dismiss_rect
                };
                let hit = QuickSettingsHit::DismissNotification(item.id);
                let toggle_hit = QuickSettingsHit::ToggleNotification(item.id);
                let row_hit = if item.is_activatable() {
                    Some(QuickSettingsHit::ActivateNotification(item.id))
                } else {
                    expandable.then(|| toggle_hit.clone())
                };
                let row_hovered = row_hit.is_some() && self.hovered == row_hit;
                let hovered = self.hovered.as_ref() == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    if hovered || row_hovered {
                        hover_bg
                    } else {
                        card
                    },
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    (1.0 * s).max(1.0),
                    border,
                );
                let stripe = match item.urgency {
                    Urgency::Critical => err,
                    Urgency::Normal => accent,
                    Urgency::Low => text_mut,
                };
                canvas.fill_rounded_rect(
                    (rect.x + (3.0 * s).round() as i32) as f32,
                    (rect.y + (7.0 * s).round() as i32) as f32,
                    (3.0 * s).round(),
                    (rect.h - (14.0 * s).round() as i32) as f32,
                    2.0,
                    stripe,
                );

                let tx = rect.x + (12.0 * s).round() as i32;
                let top = rect.y + (5.0 * s).round() as i32;
                if expanded {
                    text.draw_text_wrapped(
                        canvas,
                        &item.summary,
                        tx,
                        top,
                        sum_w,
                        row.sum_h,
                        1.25,
                        sum_style,
                    );
                    text.draw_text_wrapped(
                        canvas,
                        sub_txt,
                        tx,
                        top + row.sum_h + (2.0 * s).round() as i32,
                        sub_w,
                        row.sub_h,
                        BODY_LINE_SPACING,
                        sub_style,
                    );
                    let mut btn_y = top + row.sum_h + row.sub_h + (7.0 * s).round() as i32;
                    for (row_idx, chunk) in labels.chunks(BUTTONS_PER_ROW).enumerate() {
                        let first = row_idx * BUTTONS_PER_ROW;
                        let hovered = match self.hovered {
                            Some(QuickSettingsHit::NotificationAction(id, idx))
                                if id == item.id && idx >= first =>
                            {
                                Some(idx - first)
                            }
                            _ => None,
                        };
                        let buttons = draw_action_buttons(
                            canvas,
                            text,
                            theme,
                            chunk,
                            rect.x + rect.w - (8.0 * s).round() as i32,
                            btn_y,
                            sub_w,
                            s,
                            hovered,
                        );
                        for (idx, zone) in buttons.into_iter().enumerate() {
                            if let Some(zone) = zone.clip_y(list_top_y, list_bottom_y) {
                                self.hit_zones.push((
                                    zone,
                                    QuickSettingsHit::NotificationAction(item.id, first + idx),
                                ));
                            }
                        }
                        btn_y += btn_step;
                    }
                } else {
                    text.draw_text_ellipsized(
                        canvas,
                        &item.summary,
                        tx,
                        top,
                        sum_w,
                        (19.0 * s).round() as i32,
                        sum_style,
                    );
                    text.draw_text_ellipsized(
                        canvas,
                        &sub_txt.replace('\n', " "),
                        tx,
                        rect.y + (24.0 * s).round() as i32,
                        sub_w,
                        (18.0 * s).round() as i32,
                        sub_style,
                    );
                }
                if expandable {
                    let hot = self.hovered.as_ref() == Some(&toggle_hit);
                    text.draw_text(
                        canvas,
                        if expanded { "▴" } else { "▾" },
                        toggle_rect.x,
                        toggle_rect.y,
                        toggle_rect.w,
                        toggle_rect.h,
                        TextStyle {
                            size: body_sz * 1.3,
                            color: if hot { text_pri } else { text_mut },
                            align: TextAlign::Center,
                            ..sum_style
                        },
                    );
                }
                text.draw_text(
                    canvas,
                    &item.timestamp,
                    toggle_rect.x - (40.0 * s).round() as i32,
                    rect.y + (6.0 * s).round() as i32,
                    (38.0 * s).round() as i32,
                    (17.0 * s).round() as i32,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: (small_sz * 0.92).max(9.0),
                        bold: false,
                        color: text_mut,
                        align: TextAlign::Right,
                    },
                );
                // Small explicit dismiss `×` target
                if hovered {
                    canvas.fill_rounded_rect(
                        dismiss_rect.x as f32,
                        dismiss_rect.y as f32,
                        dismiss_rect.w as f32,
                        dismiss_rect.h as f32,
                        4.0 * s,
                        err.with_alpha(45),
                    );
                }
                text.draw_text(
                    canvas,
                    "×",
                    dismiss_rect.x,
                    dismiss_rect.y,
                    dismiss_rect.w,
                    dismiss_rect.h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: body_sz,
                        bold: true,
                        color: if hovered { err } else { text_mut },
                        align: TextAlign::Center,
                    },
                );
                for (zone, hit) in [
                    (dismiss_rect, Some(hit)),
                    (toggle_rect, expandable.then_some(toggle_hit)),
                    (rect, row_hit),
                ] {
                    if let (Some(zone), Some(hit)) = (zone.clip_y(list_top_y, list_bottom_y), hit) {
                        self.hit_zones.push((zone, hit));
                    }
                }
                y += row_h + row_gap;
            }
            if let Some(backdrop) = backdrop {
                canvas.copy_rect_from(&backdrop, 0, 0, w, list_top_y);
                canvas.copy_rect_from(&backdrop, 0, list_bottom_y, w, h - list_bottom_y);
                self.list_backdrop = Some(backdrop);
            }

            // Scrollbar when the notifications do not fit
            if let Some(sb) = vexel_ui::ScrollbarMetrics::compute(
                (pad + card_w + (3.0 * s).round() as i32) as f32,
                list_top_y as f32,
                (4.0 * s).max(3.0),
                rem_h.max(24) as f32,
                content_h as usize,
                rem_h as usize,
                (self.notif_scroll * buf_scale as f64).round() as usize,
                20.0 * s,
            ) {
                sb.render(canvas, false, false, theme);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_subview_footer_link(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        w: i32,
        h: i32,
        s: f32,
        pad: i32,
        tile_r: f32,
        card: Color,
        border: Color,
        accent: Color,
        text_pri: Color,
        text_sec: Color,
        ui_font: &str,
        body_sz: f32,
        label: &str,
        page: &'static str,
    ) -> i32 {
        let foot_h = (34.0 * s).round() as i32;
        let foot_y = h - pad - foot_h;
        let rect = HitRect {
            x: pad,
            y: foot_y,
            w: w - pad * 2,
            h: foot_h,
        };
        let hit = QuickSettingsHit::OpenSettingsPage(page);
        let hovered = self.hovered.as_ref() == Some(&hit);
        canvas.fill_rounded_rect(
            rect.x as f32,
            rect.y as f32,
            rect.w as f32,
            rect.h as f32,
            tile_r,
            if hovered { accent.with_alpha(52) } else { card },
        );
        canvas.stroke_rounded_rect(
            rect.x as f32,
            rect.y as f32,
            rect.w as f32,
            rect.h as f32,
            tile_r,
            (1.0 * s).max(1.0),
            if hovered { accent } else { border },
        );
        text.draw_text_ellipsized(
            canvas,
            label,
            rect.x + (12.0 * s).round() as i32,
            rect.y,
            rect.w - (34.0 * s).round() as i32,
            rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: (body_sz * 0.94).max(10.5),
                bold: true,
                color: if hovered { text_pri } else { text_sec },
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            "↗",
            rect.x + rect.w - (26.0 * s).round() as i32,
            rect.y,
            (20.0 * s).round() as i32,
            rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: body_sz,
                bold: true,
                color: if hovered { accent } else { text_sec },
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((rect, hit));
        foot_y - (8.0 * s).round() as i32
    }

    #[allow(clippy::too_many_arguments)]
    fn render_network_subview(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        sys: &SystemStatus,
        w: i32,
        h: i32,
        s: f32,
        pad: i32,
        gap: i32,
        tile_r: f32,
        card: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        err: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        hover_bg: Color,
        ui_font: &str,
        mono_font: &str,
        title_sz: f32,
        body_sz: f32,
        small_sz: f32,
    ) {
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let inner_w = w - pad * 2;
        let mut y = pad;

        // 1. Header: [←]  Netzwerk          [↻] [WLAN An/Aus] [×]
        let hdr_h = (26.0 * s).round() as i32;
        let back_w = (28.0 * s).round() as i32;
        let back_rect = HitRect {
            x: pad,
            y,
            w: back_w,
            h: hdr_h,
        };
        let back_hov = self.hovered == Some(QuickSettingsHit::BackToMain);
        canvas.fill_rounded_rect(
            back_rect.x as f32,
            back_rect.y as f32,
            back_rect.w as f32,
            back_rect.h as f32,
            tile_r,
            if back_hov { hover_bg } else { card },
        );
        text.draw_text(
            canvas,
            "←",
            back_rect.x,
            back_rect.y,
            back_rect.w,
            back_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((back_rect, QuickSettingsHit::BackToMain));

        let close_w = (24.0 * s).round() as i32;
        let close_rect = HitRect {
            x: w - pad - close_w,
            y,
            w: close_w,
            h: hdr_h,
        };
        if self.hovered == Some(QuickSettingsHit::Close) {
            canvas.fill_rounded_rect(
                close_rect.x as f32,
                close_rect.y as f32,
                close_rect.w as f32,
                close_rect.h as f32,
                tile_r,
                hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "×",
            close_rect.x,
            close_rect.y,
            close_rect.w,
            close_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((close_rect, QuickSettingsHit::Close));

        let wifi_on = if self.net_snapshot.available {
            self.net_snapshot.wifi_enabled
        } else {
            sys.wifi_enabled
        };
        let wifi_btn_w = (72.0 * s).round() as i32;
        let wifi_rect = HitRect {
            x: close_rect.x - (6.0 * s).round() as i32 - wifi_btn_w,
            y,
            w: wifi_btn_w,
            h: hdr_h,
        };
        let wifi_hov = self.hovered == Some(QuickSettingsHit::ToggleWifi);
        canvas.fill_rounded_rect(
            wifi_rect.x as f32,
            wifi_rect.y as f32,
            wifi_rect.w as f32,
            wifi_rect.h as f32,
            tile_r,
            if wifi_on {
                if wifi_hov {
                    accent.with_alpha(225)
                } else {
                    accent
                }
            } else if wifi_hov {
                hover_bg
            } else {
                card
            },
        );
        let wifi_lbl = if wifi_on {
            vexel_i18n::t("shell.quick_settings.net_wifi_on")
        } else {
            vexel_i18n::t("shell.quick_settings.net_wifi_off")
        };
        text.draw_text(
            canvas,
            &wifi_lbl,
            wifi_rect.x,
            wifi_rect.y,
            wifi_rect.w,
            wifi_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: if wifi_on { accent_txt } else { text_sec },
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((wifi_rect, QuickSettingsHit::ToggleWifi));

        let scan_w = (28.0 * s).round() as i32;
        let scan_rect = HitRect {
            x: wifi_rect.x - (6.0 * s).round() as i32 - scan_w,
            y,
            w: scan_w,
            h: hdr_h,
        };
        let scan_hov = self.hovered == Some(QuickSettingsHit::NetRescan);
        canvas.fill_rounded_rect(
            scan_rect.x as f32,
            scan_rect.y as f32,
            scan_rect.w as f32,
            scan_rect.h as f32,
            tile_r,
            if scan_hov { hover_bg } else { card },
        );
        text.draw_text(
            canvas,
            if self.net_loading { "…" } else { "↻" },
            scan_rect.x,
            scan_rect.y,
            scan_rect.w,
            scan_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: body_sz,
                bold: true,
                color: if self.net_loading { accent } else { text_pri },
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((scan_rect, QuickSettingsHit::NetRescan));

        let title = vexel_i18n::t("shell.quick_settings.network");
        let tx = back_rect.x + back_rect.w + (8.0 * s).round() as i32;
        text.draw_text_ellipsized(
            canvas,
            &title,
            tx,
            y,
            (scan_rect.x - tx - (6.0 * s).round() as i32).max(40),
            hdr_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        y += hdr_h + (10.0 * s).round() as i32;

        // Footer link to vexel-settings --page network
        let footer_lbl = vexel_i18n::t("shell.quick_settings.open_net_settings");
        let list_bottom = self.render_subview_footer_link(
            canvas,
            text,
            w,
            h,
            s,
            pad,
            tile_r,
            card,
            border,
            accent,
            text_pri,
            text_sec,
            ui_font,
            body_sz,
            &footer_lbl,
            "network",
        );

        // Optional status message banner
        if let Some((is_ok, ref msg)) = self.net_status_msg {
            let bh = (24.0 * s).round() as i32;
            let bcol = if is_ok { ok_col } else { err };
            canvas.fill_rounded_rect(
                pad as f32,
                y as f32,
                inner_w as f32,
                bh as f32,
                tile_r,
                bcol.with_alpha(38),
            );
            canvas.stroke_rounded_rect(
                pad as f32,
                y as f32,
                inner_w as f32,
                bh as f32,
                tile_r,
                (1.0 * s).max(1.0),
                bcol.with_alpha(150),
            );
            text.draw_text_ellipsized(
                canvas,
                msg,
                pad + (8.0 * s).round() as i32,
                y,
                inner_w - (16.0 * s).round() as i32,
                bh,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: bcol,
                    align: TextAlign::Left,
                },
            );
            y += bh + (8.0 * s).round() as i32;
        }

        // Inline password prompt card when connecting to a new secured Wi-Fi
        if let Some(ref target_ssid) = self.net_pw_ssid {
            let pw_card_h = (98.0 * s).round() as i32;
            canvas.fill_rounded_rect(
                pad as f32,
                y as f32,
                inner_w as f32,
                pw_card_h as f32,
                tile_r,
                card,
            );
            canvas.stroke_rounded_rect(
                pad as f32,
                y as f32,
                inner_w as f32,
                pw_card_h as f32,
                tile_r,
                (1.5 * s).max(1.0),
                accent,
            );
            let p_hdr = vexel_i18n::tf(
                if self.net_pw_retry {
                    "shell.quick_settings.net_pw_retry"
                } else {
                    "shell.quick_settings.net_pw_prompt"
                },
                &[("ssid", target_ssid)],
            );
            text.draw_text_ellipsized(
                canvas,
                &p_hdr,
                pad + (10.0 * s).round() as i32,
                y + (6.0 * s).round() as i32,
                inner_w - (20.0 * s).round() as i32,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let inp_y = y + (28.0 * s).round() as i32;
            let inp_h = (28.0 * s).round() as i32;
            let rev_lbl = vexel_i18n::t(if self.net_pw_reveal {
                "shell.quick_settings.net_pw_hide"
            } else {
                "shell.quick_settings.net_pw_show"
            });
            let rev_style = TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: (small_sz * 0.90).max(9.0),
                bold: false,
                color: text_sec,
                align: TextAlign::Center,
            };
            let rev_w = (text.measure_width(&rev_lbl, rev_style) + 12.0 * s)
                .max(46.0 * s)
                .round() as i32;
            let inp_w = inner_w - (20.0 * s).round() as i32 - rev_w - (6.0 * s).round() as i32;
            canvas.fill_rounded_rect(
                (pad + (10.0 * s).round() as i32) as f32,
                inp_y as f32,
                inp_w as f32,
                inp_h as f32,
                tile_r,
                Color::from_hex_or(&theme.colors.bg, Color::rgba(17, 19, 25, 255)),
            );
            canvas.stroke_rounded_rect(
                (pad + (10.0 * s).round() as i32) as f32,
                inp_y as f32,
                inp_w as f32,
                inp_h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                accent,
            );
            let shown_pw = if self.net_pw_input.is_empty() {
                vexel_i18n::t("shell.quick_settings.net_pw_placeholder")
            } else if self.net_pw_reveal {
                format!("{}|", self.net_pw_input)
            } else {
                format!("{}|", "•".repeat(self.net_pw_input.chars().count()))
            };
            text.draw_text_ellipsized(
                canvas,
                &shown_pw,
                pad + (18.0 * s).round() as i32,
                inp_y,
                (inp_w - (14.0 * s).round() as i32).max(20),
                inp_h,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: body_sz,
                    bold: false,
                    color: if self.net_pw_input.is_empty() {
                        text_mut
                    } else {
                        text_pri
                    },
                    align: TextAlign::Left,
                },
            );
            let rev_rect = HitRect {
                x: pad + (10.0 * s).round() as i32 + inp_w + (6.0 * s).round() as i32,
                y: inp_y,
                w: rev_w,
                h: inp_h,
            };
            let rev_hov = self.hovered == Some(QuickSettingsHit::NetPwToggleReveal);
            canvas.fill_rounded_rect(
                rev_rect.x as f32,
                rev_rect.y as f32,
                rev_rect.w as f32,
                rev_rect.h as f32,
                tile_r,
                if rev_hov { hover_bg } else { card },
            );
            canvas.stroke_rounded_rect(
                rev_rect.x as f32,
                rev_rect.y as f32,
                rev_rect.w as f32,
                rev_rect.h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                border,
            );
            text.draw_text(
                canvas, &rev_lbl, rev_rect.x, rev_rect.y, rev_rect.w, rev_rect.h, rev_style,
            );
            self.hit_zones
                .push((rev_rect, QuickSettingsHit::NetPwToggleReveal));

            let btn_y = inp_y + inp_h + (8.0 * s).round() as i32;
            let btn_h = (26.0 * s).round() as i32;
            let btn_w = (inner_w - (26.0 * s).round() as i32) / 2;
            let cancel_rect = HitRect {
                x: pad + (10.0 * s).round() as i32,
                y: btn_y,
                w: btn_w,
                h: btn_h,
            };
            let conn_rect = HitRect {
                x: cancel_rect.x + btn_w + (6.0 * s).round() as i32,
                y: btn_y,
                w: btn_w,
                h: btn_h,
            };
            let cancel_hov = self.hovered == Some(QuickSettingsHit::NetPwCancel);
            canvas.fill_rounded_rect(
                cancel_rect.x as f32,
                cancel_rect.y as f32,
                cancel_rect.w as f32,
                cancel_rect.h as f32,
                tile_r,
                if cancel_hov { hover_bg } else { card },
            );
            canvas.stroke_rounded_rect(
                cancel_rect.x as f32,
                cancel_rect.y as f32,
                cancel_rect.w as f32,
                cancel_rect.h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                border,
            );
            let cancel_lbl = vexel_i18n::t("common.cancel");
            text.draw_text(
                canvas,
                &cancel_lbl,
                cancel_rect.x,
                cancel_rect.y,
                cancel_rect.w,
                cancel_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: text_sec,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones
                .push((cancel_rect, QuickSettingsHit::NetPwCancel));

            let conn_hov = self.hovered == Some(QuickSettingsHit::NetPwSubmit);
            canvas.fill_rounded_rect(
                conn_rect.x as f32,
                conn_rect.y as f32,
                conn_rect.w as f32,
                conn_rect.h as f32,
                tile_r,
                if conn_hov {
                    accent.with_alpha(225)
                } else {
                    accent
                },
            );
            let conn_lbl = vexel_i18n::t("shell.quick_settings.net_connect");
            text.draw_text(
                canvas,
                &conn_lbl,
                conn_rect.x,
                conn_rect.y,
                conn_rect.w,
                conn_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: accent_txt,
                    align: TextAlign::Center,
                },
            );
            self.hit_zones
                .push((conn_rect, QuickSettingsHit::NetPwSubmit));
            y += pw_card_h + (8.0 * s).round() as i32;
        }

        // Active Ethernet / wired card (if connected)
        if let Some(eth) = self
            .net_snapshot
            .devices
            .iter()
            .find(|d| d.kind == "ethernet" && d.state.starts_with("connected"))
        {
            let eh = (42.0 * s).round() as i32;
            let erect = HitRect {
                x: pad,
                y,
                w: inner_w,
                h: eh,
            };
            canvas.fill_rounded_rect(
                erect.x as f32,
                erect.y as f32,
                erect.w as f32,
                erect.h as f32,
                tile_r,
                card,
            );
            canvas.stroke_rounded_rect(
                erect.x as f32,
                erect.y as f32,
                erect.w as f32,
                erect.h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                ok_col.with_alpha(130),
            );
            let disc_w = (76.0 * s).round() as i32;
            let disc_rect = HitRect {
                x: erect.x + erect.w - disc_w - (8.0 * s).round() as i32,
                y: erect.y + (8.0 * s).round() as i32,
                w: disc_w,
                h: eh - (16.0 * s).round() as i32,
            };
            let title_eth = if eth.connection.is_empty() {
                format!("Ethernet ({})", eth.device)
            } else {
                format!("{} ({})", eth.connection, eth.device)
            };
            text.draw_text_ellipsized(
                canvas,
                &title_eth,
                erect.x + (10.0 * s).round() as i32,
                erect.y + (4.0 * s).round() as i32,
                (disc_rect.x - erect.x - (16.0 * s).round() as i32).max(40),
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let ip_line = if eth.ip4.is_empty() {
                vexel_protocol::sys::network::device_state_label(&eth.state)
            } else {
                eth.ip4.clone()
            };
            text.draw_text_ellipsized(
                canvas,
                &ip_line,
                erect.x + (10.0 * s).round() as i32,
                erect.y + (22.0 * s).round() as i32,
                (disc_rect.x - erect.x - (16.0 * s).round() as i32).max(40),
                (16.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: (small_sz * 0.92).max(9.0),
                    bold: false,
                    color: ok_col,
                    align: TextAlign::Left,
                },
            );
            let dhit = QuickSettingsHit::NetDisconnectDevice(eth.device.clone());
            let dhov = self.hovered.as_ref() == Some(&dhit);
            canvas.fill_rounded_rect(
                disc_rect.x as f32,
                disc_rect.y as f32,
                disc_rect.w as f32,
                disc_rect.h as f32,
                tile_r,
                if dhov { err.with_alpha(55) } else { hover_bg },
            );
            let disc_lbl = vexel_i18n::t("shell.quick_settings.net_disconnect");
            text.draw_text(
                canvas,
                &disc_lbl,
                disc_rect.x,
                disc_rect.y,
                disc_rect.w,
                disc_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: (small_sz * 0.90).max(9.0),
                    bold: true,
                    color: if dhov { err } else { text_sec },
                    align: TextAlign::Center,
                },
            );
            self.hit_zones.push((disc_rect, dhit));
            y += eh + gap;
        }

        // VPN quick list (up to 2 rows if present)
        if !self.net_snapshot.vpn_connections.is_empty() {
            let lbl_h = (16.0 * s).round() as i32;
            let vpn_hdr = vexel_i18n::t("shell.quick_settings.net_vpn");
            text.draw_text(
                canvas,
                &vpn_hdr,
                pad,
                y,
                inner_w,
                lbl_h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: text_sec,
                    align: TextAlign::Left,
                },
            );
            y += lbl_h + (4.0 * s).round() as i32;
            let vrow_h = (32.0 * s).round() as i32;
            for vpn in self.net_snapshot.vpn_connections.iter().take(2) {
                if y + vrow_h > list_bottom - (40.0 * s).round() as i32 {
                    break;
                }
                let rect = HitRect {
                    x: pad,
                    y,
                    w: inner_w,
                    h: vrow_h,
                };
                let hit = QuickSettingsHit::NetToggleVpn(vpn.uuid.clone(), vpn.active);
                let hov = self.hovered.as_ref() == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    if vpn.active {
                        accent.with_alpha(44)
                    } else if hov {
                        hover_bg
                    } else {
                        card
                    },
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    (1.0 * s).max(1.0),
                    if vpn.active { accent } else { border },
                );
                text.draw_text_ellipsized(
                    canvas,
                    &vpn.name,
                    rect.x + (10.0 * s).round() as i32,
                    rect.y,
                    rect.w - (94.0 * s).round() as i32,
                    rect.h,
                    TextStyle {
                        font_family: Some(ui_font),
                        monospace: false,
                        size: body_sz,
                        bold: vpn.active,
                        color: text_pri,
                        align: TextAlign::Left,
                    },
                );
                let vstate = if vpn.active {
                    vexel_i18n::t("shell.quick_settings.net_connected")
                } else {
                    vexel_i18n::t("shell.quick_settings.net_connect")
                };
                text.draw_text(
                    canvas,
                    &vstate,
                    rect.x + rect.w - (86.0 * s).round() as i32,
                    rect.y,
                    (78.0 * s).round() as i32,
                    rect.h,
                    TextStyle {
                        font_family: Some(ui_font),
                        monospace: false,
                        size: small_sz,
                        bold: true,
                        color: if vpn.active { ok_col } else { accent },
                        align: TextAlign::Right,
                    },
                );
                self.hit_zones.push((rect, hit));
                y += vrow_h + (5.0 * s).round() as i32;
            }
            y += (3.0 * s).round() as i32;
        }

        // Wi-Fi networks list
        let wifi_hdr = vexel_i18n::t("shell.quick_settings.net_wifi_list");
        let lbl_h = (16.0 * s).round() as i32;
        text.draw_text(
            canvas,
            &wifi_hdr,
            pad,
            y,
            inner_w,
            lbl_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        y += lbl_h + (6.0 * s).round() as i32;

        let rem_h = (list_bottom - y).max(0);
        self.notif_area_rect = Some(HitRect {
            x: pad,
            y,
            w: inner_w,
            h: rem_h,
        });

        if !wifi_on {
            let off_msg = vexel_i18n::t("shell.quick_settings.net_wifi_disabled_hint");
            text.draw_text(
                canvas,
                &off_msg,
                pad,
                y,
                inner_w,
                rem_h.max((40.0 * s).round() as i32),
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
            return;
        }

        let nets = &self.net_snapshot.wifi_networks;
        if nets.is_empty() {
            let empty_msg = if self.net_loading {
                vexel_i18n::t("shell.quick_settings.net_scanning")
            } else {
                vexel_i18n::t("shell.quick_settings.net_no_wifi")
            };
            text.draw_text(
                canvas,
                &empty_msg,
                pad,
                y,
                inner_w,
                rem_h.max((40.0 * s).round() as i32),
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
            return;
        }

        let row_h = (40.0 * s).round() as i32;
        let row_gap = (5.0 * s).round() as i32;
        let max_rows = ((rem_h + row_gap) / (row_h + row_gap)).max(1) as usize;
        self.sub_scroll_max = nets.len().saturating_sub(max_rows);
        self.sub_scroll = self.sub_scroll.min(self.sub_scroll_max);
        let has_sb = nets.len() > max_rows;
        let sb_w = if has_sb { (8.0 * s).round() as i32 } else { 0 };
        let row_w = (inner_w - sb_w).max(80);
        let list_top_y = y;

        for (offset, net) in nets.iter().enumerate().skip(self.sub_scroll).take(max_rows) {
            let rect = HitRect {
                x: pad,
                y,
                w: row_w,
                h: row_h,
            };
            let hit = QuickSettingsHit::NetConnectWifi(offset);
            let hov = self.hovered.as_ref() == Some(&hit);
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                tile_r,
                if net.in_use {
                    accent.with_alpha(44)
                } else if hov {
                    hover_bg
                } else {
                    card
                },
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                if net.in_use { accent } else { border },
            );

            // 4-bar signal indicator on the left
            draw_signal_bars(
                canvas,
                (rect.x + (10.0 * s).round() as i32) as f32,
                (rect.y + (11.0 * s).round() as i32) as f32,
                s,
                net.signal,
                if net.in_use { ok_col } else { accent },
                border,
            );

            let nx = rect.x + (34.0 * s).round() as i32;
            let right_badge_w = (82.0 * s).round() as i32;
            let nw = (rect.w - (44.0 * s).round() as i32 - right_badge_w).max(40);
            text.draw_text_ellipsized(
                canvas,
                &net.ssid,
                nx,
                rect.y + (4.0 * s).round() as i32,
                nw,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: net.in_use,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let sec_txt = if net.is_secured() {
                format!("{} · {}%", net.security, net.signal)
            } else {
                format!("Open · {}%", net.signal)
            };
            text.draw_text_ellipsized(
                canvas,
                &sec_txt,
                nx,
                rect.y + (21.0 * s).round() as i32,
                nw,
                (15.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: (small_sz * 0.88).max(8.5),
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );

            let badge = if net.in_use {
                vexel_i18n::t("shell.quick_settings.net_connected")
            } else if net.saved {
                vexel_i18n::t("shell.quick_settings.net_saved")
            } else if net.is_secured() {
                "🔒".to_string()
            } else {
                vexel_i18n::t("shell.quick_settings.net_connect")
            };
            text.draw_text(
                canvas,
                &badge,
                rect.x + rect.w - right_badge_w - (8.0 * s).round() as i32,
                rect.y,
                right_badge_w,
                rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: (small_sz * 0.92).max(9.0),
                    bold: net.in_use,
                    color: if net.in_use {
                        ok_col
                    } else if net.saved {
                        accent
                    } else {
                        text_sec
                    },
                    align: TextAlign::Right,
                },
            );

            self.hit_zones.push((rect, hit));
            y += row_h + row_gap;
        }

        if let Some(sb) = vexel_ui::ScrollbarMetrics::compute(
            (pad + row_w + (3.0 * s).round() as i32) as f32,
            list_top_y as f32,
            (4.0 * s).max(3.0),
            (y - list_top_y - row_gap).max(24) as f32,
            nets.len(),
            max_rows,
            self.sub_scroll,
            20.0 * s,
        ) {
            sb.render(canvas, false, false, theme);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_bluetooth_subview(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        sys: &SystemStatus,
        w: i32,
        h: i32,
        s: f32,
        pad: i32,
        tile_r: f32,
        card: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        err: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        hover_bg: Color,
        ui_font: &str,
        mono_font: &str,
        title_sz: f32,
        body_sz: f32,
        small_sz: f32,
    ) {
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let inner_w = w - pad * 2;
        let mut y = pad;

        let hdr_h = (26.0 * s).round() as i32;
        let back_w = (28.0 * s).round() as i32;
        let back_rect = HitRect {
            x: pad,
            y,
            w: back_w,
            h: hdr_h,
        };
        canvas.fill_rounded_rect(
            back_rect.x as f32,
            back_rect.y as f32,
            back_rect.w as f32,
            back_rect.h as f32,
            tile_r,
            if self.hovered == Some(QuickSettingsHit::BackToMain) {
                hover_bg
            } else {
                card
            },
        );
        text.draw_text(
            canvas,
            "←",
            back_rect.x,
            back_rect.y,
            back_rect.w,
            back_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((back_rect, QuickSettingsHit::BackToMain));

        let close_w = (24.0 * s).round() as i32;
        let close_rect = HitRect {
            x: w - pad - close_w,
            y,
            w: close_w,
            h: hdr_h,
        };
        if self.hovered == Some(QuickSettingsHit::Close) {
            canvas.fill_rounded_rect(
                close_rect.x as f32,
                close_rect.y as f32,
                close_rect.w as f32,
                close_rect.h as f32,
                tile_r,
                hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "×",
            close_rect.x,
            close_rect.y,
            close_rect.w,
            close_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((close_rect, QuickSettingsHit::Close));

        let powered = if self.bt_snapshot.available {
            self.bt_snapshot.powered
        } else {
            sys.bluetooth.powered
        };
        let pow_w = (68.0 * s).round() as i32;
        let pow_rect = HitRect {
            x: close_rect.x - (6.0 * s).round() as i32 - pow_w,
            y,
            w: pow_w,
            h: hdr_h,
        };
        let pow_hov = self.hovered == Some(QuickSettingsHit::ToggleBluetooth);
        canvas.fill_rounded_rect(
            pow_rect.x as f32,
            pow_rect.y as f32,
            pow_rect.w as f32,
            pow_rect.h as f32,
            tile_r,
            if powered {
                if pow_hov {
                    accent.with_alpha(225)
                } else {
                    accent
                }
            } else if pow_hov {
                hover_bg
            } else {
                card
            },
        );
        let pow_lbl = if powered {
            vexel_i18n::t("shell.quick_settings.bt_on")
        } else {
            vexel_i18n::t("shell.quick_settings.bt_off")
        };
        text.draw_text(
            canvas,
            &pow_lbl,
            pow_rect.x,
            pow_rect.y,
            pow_rect.w,
            pow_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: if powered { accent_txt } else { text_sec },
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((pow_rect, QuickSettingsHit::ToggleBluetooth));

        let scan_w = (28.0 * s).round() as i32;
        let scan_rect = HitRect {
            x: pow_rect.x - (6.0 * s).round() as i32 - scan_w,
            y,
            w: scan_w,
            h: hdr_h,
        };
        canvas.fill_rounded_rect(
            scan_rect.x as f32,
            scan_rect.y as f32,
            scan_rect.w as f32,
            scan_rect.h as f32,
            tile_r,
            if self.hovered == Some(QuickSettingsHit::BtRescan) {
                hover_bg
            } else {
                card
            },
        );
        text.draw_text(
            canvas,
            if self.bt_loading { "…" } else { "↻" },
            scan_rect.x,
            scan_rect.y,
            scan_rect.w,
            scan_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: body_sz,
                bold: true,
                color: if self.bt_loading { accent } else { text_pri },
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((scan_rect, QuickSettingsHit::BtRescan));

        let title = vexel_i18n::t("shell.quick_settings.bluetooth");
        let tx = back_rect.x + back_rect.w + (8.0 * s).round() as i32;
        text.draw_text_ellipsized(
            canvas,
            &title,
            tx,
            y,
            (scan_rect.x - tx - (6.0 * s).round() as i32).max(40),
            hdr_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        y += hdr_h + (10.0 * s).round() as i32;

        let footer_lbl = vexel_i18n::t("shell.quick_settings.open_bt_settings");
        let list_bottom = self.render_subview_footer_link(
            canvas,
            text,
            w,
            h,
            s,
            pad,
            tile_r,
            card,
            border,
            accent,
            text_pri,
            text_sec,
            ui_font,
            body_sz,
            &footer_lbl,
            "bluetooth",
        );

        if let Some((is_ok, ref msg)) = self.bt_status_msg {
            let bh = (24.0 * s).round() as i32;
            let bcol = if is_ok { ok_col } else { err };
            canvas.fill_rounded_rect(
                pad as f32,
                y as f32,
                inner_w as f32,
                bh as f32,
                tile_r,
                bcol.with_alpha(38),
            );
            canvas.stroke_rounded_rect(
                pad as f32,
                y as f32,
                inner_w as f32,
                bh as f32,
                tile_r,
                (1.0 * s).max(1.0),
                bcol.with_alpha(150),
            );
            text.draw_text_ellipsized(
                canvas,
                msg,
                pad + (8.0 * s).round() as i32,
                y,
                inner_w - (16.0 * s).round() as i32,
                bh,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: bcol,
                    align: TextAlign::Left,
                },
            );
            y += bh + (8.0 * s).round() as i32;
        }

        let rem_h = (list_bottom - y).max(0);
        self.notif_area_rect = Some(HitRect {
            x: pad,
            y,
            w: inner_w,
            h: rem_h,
        });

        if !powered {
            let msg = vexel_i18n::t("shell.quick_settings.bt_disabled_hint");
            text.draw_text(
                canvas,
                &msg,
                pad,
                y,
                inner_w,
                rem_h.max((40.0 * s).round() as i32),
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
            return;
        }

        let devs = &self.bt_snapshot.devices;
        if devs.is_empty() {
            let msg = if self.bt_loading {
                vexel_i18n::t("shell.quick_settings.bt_scanning")
            } else {
                vexel_i18n::t("shell.quick_settings.bt_no_devices")
            };
            text.draw_text(
                canvas,
                &msg,
                pad,
                y,
                inner_w,
                rem_h.max((40.0 * s).round() as i32),
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
            return;
        }

        let row_h = (42.0 * s).round() as i32;
        let row_gap = (5.0 * s).round() as i32;
        let max_rows = ((rem_h + row_gap) / (row_h + row_gap)).max(1) as usize;
        self.sub_scroll_max = devs.len().saturating_sub(max_rows);
        self.sub_scroll = self.sub_scroll.min(self.sub_scroll_max);
        let has_sb = devs.len() > max_rows;
        let sb_w = if has_sb { (8.0 * s).round() as i32 } else { 0 };
        let row_w = (inner_w - sb_w).max(80);
        let list_top_y = y;

        for (idx, dev) in devs.iter().enumerate().skip(self.sub_scroll).take(max_rows) {
            let rect = HitRect {
                x: pad,
                y,
                w: row_w,
                h: row_h,
            };
            let hit = QuickSettingsHit::BtDeviceAction(idx);
            let hov = self.hovered.as_ref() == Some(&hit);
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                tile_r,
                if dev.connected {
                    accent.with_alpha(44)
                } else if hov {
                    hover_bg
                } else {
                    card
                },
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                tile_r,
                (1.0 * s).max(1.0),
                if dev.connected { accent } else { border },
            );
            let bdg_w = (44.0 * s).round() as i32;
            let bdg_h = (20.0 * s).round() as i32;
            let bdg_x = rect.x + (8.0 * s).round() as i32;
            let bdg_y = rect.y + (rect.h - bdg_h) / 2;
            canvas.fill_rounded_rect(
                bdg_x as f32,
                bdg_y as f32,
                bdg_w as f32,
                bdg_h as f32,
                4.0 * s,
                if dev.connected {
                    ok_col.with_alpha(48)
                } else {
                    hover_bg
                },
            );
            text.draw_text(
                canvas,
                dev.kind_badge(),
                bdg_x,
                bdg_y,
                bdg_w,
                bdg_h,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: (small_sz * 0.80).max(8.0),
                    bold: true,
                    color: if dev.connected { ok_col } else { text_sec },
                    align: TextAlign::Center,
                },
            );

            let nx = bdg_x + bdg_w + (8.0 * s).round() as i32;
            let right_w = (88.0 * s).round() as i32;
            let nw = (rect.x + rect.w - nx - right_w - (8.0 * s).round() as i32).max(40);
            text.draw_text_ellipsized(
                canvas,
                &dev.name,
                nx,
                rect.y + (4.0 * s).round() as i32,
                nw,
                (18.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: dev.connected,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            let sub = if let Some(bat) = dev.battery_pct {
                format!("{} · {}%", dev.mac, bat)
            } else {
                dev.mac.clone()
            };
            text.draw_text_ellipsized(
                canvas,
                &sub,
                nx,
                rect.y + (22.0 * s).round() as i32,
                nw,
                (15.0 * s).round() as i32,
                TextStyle {
                    font_family: Some(mono_font),
                    monospace: true,
                    size: (small_sz * 0.85).max(8.5),
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );

            let act_lbl = if dev.connected {
                vexel_i18n::t("shell.quick_settings.net_connected")
            } else if dev.paired {
                vexel_i18n::t("shell.quick_settings.net_connect")
            } else {
                vexel_i18n::t("shell.quick_settings.bt_pair")
            };
            text.draw_text(
                canvas,
                &act_lbl,
                rect.x + rect.w - right_w - (8.0 * s).round() as i32,
                rect.y,
                right_w,
                rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: (small_sz * 0.90).max(9.0),
                    bold: dev.connected,
                    color: if dev.connected { ok_col } else { accent },
                    align: TextAlign::Right,
                },
            );
            self.hit_zones.push((rect, hit));
            y += row_h + row_gap;
        }

        if let Some(sb) = vexel_ui::ScrollbarMetrics::compute(
            (pad + row_w + (3.0 * s).round() as i32) as f32,
            list_top_y as f32,
            (4.0 * s).max(3.0),
            (y - list_top_y - row_gap).max(24) as f32,
            devs.len(),
            max_rows,
            self.sub_scroll,
            20.0 * s,
        ) {
            sb.render(canvas, false, false, theme);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_audio_subview(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        w: i32,
        h: i32,
        s: f32,
        pad: i32,
        tile_r: f32,
        card: Color,
        border: Color,
        accent: Color,
        text_pri: Color,
        text_sec: Color,
        text_mut: Color,
        hover_bg: Color,
        ui_font: &str,
        mono_font: &str,
        title_sz: f32,
        body_sz: f32,
        small_sz: f32,
    ) {
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
        let inner_w = w - pad * 2;
        let mut y = pad;

        let hdr_h = (26.0 * s).round() as i32;
        let back_w = (28.0 * s).round() as i32;
        let back_rect = HitRect {
            x: pad,
            y,
            w: back_w,
            h: hdr_h,
        };
        canvas.fill_rounded_rect(
            back_rect.x as f32,
            back_rect.y as f32,
            back_rect.w as f32,
            back_rect.h as f32,
            tile_r,
            if self.hovered == Some(QuickSettingsHit::BackToMain) {
                hover_bg
            } else {
                card
            },
        );
        text.draw_text(
            canvas,
            "←",
            back_rect.x,
            back_rect.y,
            back_rect.w,
            back_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((back_rect, QuickSettingsHit::BackToMain));

        let close_w = (24.0 * s).round() as i32;
        let close_rect = HitRect {
            x: w - pad - close_w,
            y,
            w: close_w,
            h: hdr_h,
        };
        if self.hovered == Some(QuickSettingsHit::Close) {
            canvas.fill_rounded_rect(
                close_rect.x as f32,
                close_rect.y as f32,
                close_rect.w as f32,
                close_rect.h as f32,
                tile_r,
                hover_bg,
            );
        }
        text.draw_text(
            canvas,
            "×",
            close_rect.x,
            close_rect.y,
            close_rect.w,
            close_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: false,
                color: text_sec,
                align: TextAlign::Center,
            },
        );
        self.hit_zones.push((close_rect, QuickSettingsHit::Close));

        let ref_w = (28.0 * s).round() as i32;
        let ref_rect = HitRect {
            x: close_rect.x - (6.0 * s).round() as i32 - ref_w,
            y,
            w: ref_w,
            h: hdr_h,
        };
        canvas.fill_rounded_rect(
            ref_rect.x as f32,
            ref_rect.y as f32,
            ref_rect.w as f32,
            ref_rect.h as f32,
            tile_r,
            if self.hovered == Some(QuickSettingsHit::AudioRefresh) {
                hover_bg
            } else {
                card
            },
        );
        text.draw_text(
            canvas,
            if self.audio_loading { "…" } else { "↻" },
            ref_rect.x,
            ref_rect.y,
            ref_rect.w,
            ref_rect.h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: body_sz,
                bold: true,
                color: if self.audio_loading { accent } else { text_pri },
                align: TextAlign::Center,
            },
        );
        self.hit_zones
            .push((ref_rect, QuickSettingsHit::AudioRefresh));

        let title = vexel_i18n::t("shell.quick_settings.audio_devices");
        let tx = back_rect.x + back_rect.w + (8.0 * s).round() as i32;
        text.draw_text_ellipsized(
            canvas,
            &title,
            tx,
            y,
            (ref_rect.x - tx - (6.0 * s).round() as i32).max(40),
            hdr_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: title_sz,
                bold: true,
                color: text_pri,
                align: TextAlign::Left,
            },
        );
        y += hdr_h + (10.0 * s).round() as i32;

        let footer_lbl = vexel_i18n::t("shell.quick_settings.open_audio_settings");
        let list_bottom = self.render_subview_footer_link(
            canvas,
            text,
            w,
            h,
            s,
            pad,
            tile_r,
            card,
            border,
            accent,
            text_pri,
            text_sec,
            ui_font,
            body_sz,
            &footer_lbl,
            "audio",
        );

        let lbl_h = (18.0 * s).round() as i32;
        let row_h = (36.0 * s).round() as i32;
        let row_gap = (5.0 * s).round() as i32;

        // Output devices (Sinks)
        let out_hdr = vexel_i18n::t("shell.quick_settings.audio_outputs");
        text.draw_text(
            canvas,
            &out_hdr,
            pad,
            y,
            inner_w,
            lbl_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        y += lbl_h + (5.0 * s).round() as i32;

        if self.audio_snapshot.sinks.is_empty() {
            let msg = vexel_i18n::t("shell.quick_settings.audio_none");
            text.draw_text(
                canvas,
                &msg,
                pad,
                y,
                inner_w,
                row_h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
            y += row_h + (8.0 * s).round() as i32;
        } else {
            for sink in self.audio_snapshot.sinks.iter().take(5) {
                if y + row_h > list_bottom - (80.0 * s).round() as i32 {
                    break;
                }
                let rect = HitRect {
                    x: pad,
                    y,
                    w: inner_w,
                    h: row_h,
                };
                let hit = QuickSettingsHit::AudioSelectSink(sink.name.clone());
                let hov = self.hovered.as_ref() == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    if sink.is_default {
                        accent.with_alpha(44)
                    } else if hov {
                        hover_bg
                    } else {
                        card
                    },
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    (1.0 * s).max(1.0),
                    if sink.is_default { accent } else { border },
                );
                let pct_w = (46.0 * s).round() as i32;
                text.draw_text_ellipsized(
                    canvas,
                    &sink.description,
                    rect.x + (10.0 * s).round() as i32,
                    rect.y,
                    (rect.w - pct_w - (18.0 * s).round() as i32).max(40),
                    rect.h,
                    TextStyle {
                        font_family: Some(ui_font),
                        monospace: false,
                        size: body_sz,
                        bold: sink.is_default,
                        color: if sink.is_default { text_pri } else { text_sec },
                        align: TextAlign::Left,
                    },
                );
                let val = if sink.muted {
                    "MUTE".to_string()
                } else {
                    format!("{}%", sink.volume_pct)
                };
                text.draw_text(
                    canvas,
                    &val,
                    rect.x + rect.w - pct_w - (8.0 * s).round() as i32,
                    rect.y,
                    pct_w,
                    rect.h,
                    TextStyle {
                        font_family: Some(mono_font),
                        monospace: true,
                        size: small_sz,
                        bold: sink.is_default,
                        color: if sink.is_default { ok_col } else { text_mut },
                        align: TextAlign::Right,
                    },
                );
                self.hit_zones.push((rect, hit));
                y += row_h + row_gap;
            }
            y += (6.0 * s).round() as i32;
        }

        // Input devices (Microphones) + quick mic mute
        let in_hdr = vexel_i18n::t("shell.quick_settings.audio_inputs");
        let mic_btn_w = (88.0 * s).round() as i32;
        text.draw_text(
            canvas,
            &in_hdr,
            pad,
            y,
            inner_w - mic_btn_w - (6.0 * s).round() as i32,
            lbl_h,
            TextStyle {
                font_family: Some(ui_font),
                monospace: false,
                size: small_sz,
                bold: true,
                color: text_sec,
                align: TextAlign::Left,
            },
        );
        if !self.audio_snapshot.sources.is_empty() {
            let mic_muted = self
                .audio_snapshot
                .default_source()
                .map(|d| d.muted)
                .unwrap_or(false);
            let mic_rect = HitRect {
                x: pad + inner_w - mic_btn_w,
                y: y - (2.0 * s).round() as i32,
                w: mic_btn_w,
                h: lbl_h + (4.0 * s).round() as i32,
            };
            let mic_hov = self.hovered == Some(QuickSettingsHit::AudioToggleMicMute);
            if mic_hov {
                canvas.fill_rounded_rect(
                    mic_rect.x as f32,
                    mic_rect.y as f32,
                    mic_rect.w as f32,
                    mic_rect.h as f32,
                    tile_r,
                    hover_bg,
                );
            }
            let mic_lbl = if mic_muted {
                vexel_i18n::t("shell.quick_settings.audio_mic_muted")
            } else {
                vexel_i18n::t("shell.quick_settings.audio_mic_on")
            };
            text.draw_text(
                canvas,
                &mic_lbl,
                mic_rect.x,
                mic_rect.y,
                mic_rect.w,
                mic_rect.h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: small_sz,
                    bold: true,
                    color: if mic_muted {
                        Color::from_hex_or(&theme.colors.err, Color::WHITE)
                    } else {
                        accent
                    },
                    align: TextAlign::Right,
                },
            );
            self.hit_zones
                .push((mic_rect, QuickSettingsHit::AudioToggleMicMute));
        }
        y += lbl_h + (6.0 * s).round() as i32;

        if self.audio_snapshot.sources.is_empty() {
            let msg = vexel_i18n::t("shell.quick_settings.audio_none");
            text.draw_text(
                canvas,
                &msg,
                pad,
                y,
                inner_w,
                row_h,
                TextStyle {
                    font_family: Some(ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
        } else {
            for src in self.audio_snapshot.sources.iter().take(4) {
                if y + row_h > list_bottom {
                    break;
                }
                let rect = HitRect {
                    x: pad,
                    y,
                    w: inner_w,
                    h: row_h,
                };
                let hit = QuickSettingsHit::AudioSelectSource(src.name.clone());
                let hov = self.hovered.as_ref() == Some(&hit);
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    if src.is_default {
                        accent.with_alpha(44)
                    } else if hov {
                        hover_bg
                    } else {
                        card
                    },
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    tile_r,
                    (1.0 * s).max(1.0),
                    if src.is_default { accent } else { border },
                );
                let pct_w = (46.0 * s).round() as i32;
                text.draw_text_ellipsized(
                    canvas,
                    &src.description,
                    rect.x + (10.0 * s).round() as i32,
                    rect.y,
                    (rect.w - pct_w - (18.0 * s).round() as i32).max(40),
                    rect.h,
                    TextStyle {
                        font_family: Some(ui_font),
                        monospace: false,
                        size: body_sz,
                        bold: src.is_default,
                        color: if src.is_default { text_pri } else { text_sec },
                        align: TextAlign::Left,
                    },
                );
                let val = if src.muted {
                    "MUTE".to_string()
                } else {
                    format!("{}%", src.volume_pct)
                };
                text.draw_text(
                    canvas,
                    &val,
                    rect.x + rect.w - pct_w - (8.0 * s).round() as i32,
                    rect.y,
                    pct_w,
                    rect.h,
                    TextStyle {
                        font_family: Some(mono_font),
                        monospace: true,
                        size: small_sz,
                        bold: src.is_default,
                        color: if src.is_default { ok_col } else { text_mut },
                        align: TextAlign::Right,
                    },
                );
                self.hit_zones.push((rect, hit));
                y += row_h + row_gap;
            }
        }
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
    let max_h = (16.0 * s).round().max(10.0);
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
    use crate::notifications::NotificationStore;
    use crate::system::{BatteryStatus, MediaStatus};
    use vexel_protocol::sys::network::WifiNetwork;

    fn theme() -> Theme {
        Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("parse catppuccin-mocha theme")
    }

    fn laptop(media: bool) -> SystemStatus {
        let mut sys = SystemStatus {
            brightness_pct: Some(60),
            battery: Some(BatteryStatus {
                percent: 80,
                charging: false,
                full: false,
            }),
            power_profile: Some(PowerProfile::Balanced),
            media: media.then(|| MediaStatus {
                playing: true,
                title: "Title".into(),
                artist: "Artist".into(),
                player: "player".into(),
            }),
            ..SystemStatus::default()
        };
        sys.bluetooth.available = true;
        sys
    }

    fn notifications(count: u32) -> NotificationStore {
        let mut store = NotificationStore::new();
        for id in 1..=count {
            store.push(
                id,
                0,
                "App".into(),
                format!("Message {id}"),
                "Text\nmore text".into(),
                Urgency::Normal,
                None,
                5000,
            );
        }
        store
    }

    struct Panel {
        state: QuickSettingsState,
        canvas: Canvas,
        text: TextEngine,
        theme: Theme,
        sys: SystemStatus,
        buf_scale: f32,
    }

    impl Panel {
        fn new(sys: SystemStatus, max_h: u32, buf_scale: f32) -> Self {
            let h = quick_settings_height(&sys, max_h);
            assert!(h <= max_h);
            let px = |v: u32| (v as f32 * buf_scale).round() as u32;
            Self {
                state: QuickSettingsState::new(),
                canvas: Canvas::new(px(QS_WIDTH), px(h)).unwrap(),
                text: TextEngine::new(),
                theme: theme(),
                sys,
                buf_scale,
            }
        }

        fn render(&mut self, store: &NotificationStore) {
            self.state.render(
                &mut self.canvas,
                &mut self.text,
                &self.theme,
                &self.sys,
                false,
                false,
                4200,
                &store.items,
                self.buf_scale,
            );
        }

        /// The ids whose whole row is on screen, and the ids shown at all.
        fn shown(&self) -> (Vec<u32>, Vec<u32>) {
            let area = self.state.notif_area_rect.unwrap();
            assert!(area.y + area.h <= self.canvas.height() as i32);
            let row_h = (NOTIF_ROW_H * ui_layout_scale(self.buf_scale)).round() as i32;
            let mut whole = Vec::new();
            let mut any = Vec::new();
            for (rect, hit) in &self.state.hit_zones {
                if let QuickSettingsHit::ToggleNotification(id) = hit {
                    if rect.w > area.w / 2 {
                        assert!(rect.y >= area.y && rect.y + rect.h <= area.y + area.h);
                        any.push(*id);
                        if rect.h == row_h {
                            whole.push(*id);
                        }
                    }
                }
            }
            (whole, any)
        }
    }

    #[test]
    fn every_notification_can_be_scrolled_to() {
        // 1080p at 150 %, a 768 px laptop and a full HD desktop, each without the taskbar.
        for (max_h, buf_scale) in [(664, 1.5), (712, 1.0), (1024, 1.0)] {
            for media in [false, true] {
                for count in [1, 3, 9] {
                    let store = notifications(count);
                    let mut panel = Panel::new(laptop(media), max_h, buf_scale);
                    panel.render(&store);
                    let (first, _) = panel.shown();
                    assert_eq!(first.first(), Some(&count), "{max_h} {media} {count}");
                    let mut seen = first;
                    for _ in 0..count {
                        panel.state.scroll_notifications(62.0);
                        panel.render(&store);
                        seen.extend(panel.shown().0);
                    }
                    for id in 1..=count {
                        assert!(seen.contains(&id), "{id} of {count} at {max_h} {media}");
                    }
                    // Scrolled to the end, not past it.
                    assert_eq!(panel.shown().0.last(), Some(&1));
                }
            }
        }
    }

    #[test]
    fn a_notification_opens_to_its_whole_text_and_all_actions() {
        use crate::notifications::NotificationEvent;
        let long = "One sentence of a long message. ".repeat(30);
        let mut store = NotificationStore::new();
        for (id, body, actions) in [
            (1, long.as_str(), vec![]),
            (2, "Call", vec![("yes", "Accept"), ("no", "Decline")]),
            (3, "Short", vec![]),
            (4, "Mail", vec![("default", "")]),
        ] {
            store.apply_event(NotificationEvent::Added {
                id,
                replaces_id: 0,
                app_name: "App".into(),
                summary: format!("Message {id}"),
                body: body.into(),
                urgency: Urgency::Normal,
                actions: actions
                    .iter()
                    .map(|(k, l)| (k.to_string(), l.to_string()))
                    .collect(),
                transient: false,
                timeout_ms: -1,
            });
        }
        let mut panel = Panel::new(laptop(false), 1024, 1.0);
        panel.render(&store);
        let zones = |panel: &Panel, hit: &QuickSettingsHit| -> Vec<HitRect> {
            let zones = panel.state.hit_zones.iter();
            zones.filter(|(_, h)| h == hit).map(|(r, _)| *r).collect()
        };
        let toggle = QuickSettingsHit::ToggleNotification;
        let row_at = |panel: &Panel, id: u32| {
            // Left part of the row, next to the `×` of the notification.
            let x = zones(panel, &QuickSettingsHit::DismissNotification(id))[0];
            let left = panel.state.notif_area_rect.unwrap().x + 20;
            let s = panel.state.render_scale as f64;
            panel
                .state
                .hit_test(left as f64 / s, (x.y + x.h / 2) as f64 / s)
        };
        // Newest first: 4 opens its program, 3 has nothing more to show, 2 has buttons.
        assert_eq!(
            row_at(&panel, 4),
            Some(QuickSettingsHit::ActivateNotification(4))
        );
        assert_eq!(row_at(&panel, 3), None);
        assert_eq!(row_at(&panel, 2), Some(toggle(2)));
        let action = |idx| QuickSettingsHit::NotificationAction(2, idx);
        assert!(zones(&panel, &action(0)).is_empty());

        panel.state.toggle_notification(2);
        panel.render(&store);
        let (yes, no) = (zones(&panel, &action(0))[0], zones(&panel, &action(1))[0]);
        assert!(yes.x + yes.w <= no.x);
        assert_eq!(yes.y, no.y);
        panel.state.toggle_notification(2);
        panel.render(&store);

        // The long one needs several times the height of a row, all of it can be scrolled to.
        let before = panel.state.notif_scroll_max;
        panel.state.toggle_notification(1);
        panel.render(&store);
        let row_h = (NOTIF_ROW_H * ui_layout_scale(1.0)) as f64;
        assert!(panel.state.notif_scroll_max > before + 3.0 * row_h);
        panel.state.scroll_notifications(1e6);
        panel.render(&store);
        assert_eq!(panel.state.notif_scroll, panel.state.notif_scroll_max);
        assert!(zones(&panel, &toggle(1)).iter().any(|r| r.h as f64 > row_h));
        panel.state.toggle_notification(1);
        panel.render(&store);
        assert_eq!(panel.state.notif_scroll_max, before);
    }

    #[test]
    fn panel_height_matches_what_is_drawn() {
        let mut desktop = laptop(false);
        desktop.bluetooth.available = false;
        desktop.battery = None;
        desktop.brightness_pct = None;
        desktop.power_profile = None;
        let store = notifications(3);
        for sys in [desktop, laptop(false), laptop(true)] {
            for buf_scale in [1.0, 1.25, 1.5, 2.0] {
                let mut panel = Panel::new(sys.clone(), 1000, buf_scale);
                panel.render(&store);
                assert_eq!(panel.shown().1.len(), 3, "three rows fit on a tall screen");
                let area = panel.state.notif_area_rect.unwrap();
                let sections = MainSections::fitting(&sys, 1000.0);
                let above = panel.canvas.height() as f32 - area.h as f32;
                let expected = sections.height_above_list(&sys) * ui_layout_scale(buf_scale);
                assert!(
                    above <= expected && above >= expected - 10.0 * buf_scale,
                    "drawn {above}, calculated {expected}"
                );
            }
        }
    }

    #[test]
    fn a_short_screen_drops_sections_before_the_notifications() {
        let sys = laptop(true);
        let all = MainSections::fitting(&sys, 1000.0);
        assert!(all.scale && all.power && all.media);
        let short = MainSections::fitting(&sys, 664.0);
        assert!(!short.scale && short.power && short.media);
        // The panel asked for and the panel drawn agree on what is shown.
        for max_h in 300..1000 {
            let h = quick_settings_height(&sys, max_h);
            assert_eq!(
                MainSections::fitting(&sys, max_h as f32),
                MainSections::fitting(&sys, h as f32),
                "{max_h}"
            );
        }
    }

    #[test]
    fn the_wifi_list_scrolls_to_its_last_network() {
        use vexel_protocol::sys::network::{NetDeviceInfo, SavedConnection, WifiNetwork};
        let mut panel = Panel::new(laptop(true), 664, 1.0);
        panel.state.view = QuickSettingsView::Network;
        let snap = &mut panel.state.net_snapshot;
        snap.available = true;
        snap.wifi_enabled = true;
        snap.devices = vec![NetDeviceInfo {
            device: "enp0s1".into(),
            kind: "ethernet".into(),
            state: "connected".into(),
            connection: "LAN".into(),
            ip4: String::new(),
            gateway: String::new(),
            dns: Vec::new(),
            mac: String::new(),
        }];
        snap.vpn_connections = (0..2)
            .map(|i| SavedConnection {
                name: format!("vpn{i}"),
                uuid: format!("u{i}"),
                kind: "vpn".into(),
                device: String::new(),
                active: false,
                autoconnect: false,
                is_vpn: true,
                ip4_method: String::new(),
                ip4_addr: String::new(),
                ip4_gateway: String::new(),
                ip4_dns: String::new(),
            })
            .collect();
        snap.wifi_networks = (0..12)
            .map(|i| WifiNetwork {
                ssid: format!("net{i}"),
                bssid: String::new(),
                signal: 60,
                security: "WPA2".into(),
                in_use: false,
                saved: false,
                freq_mhz: 2412,
            })
            .collect();
        let store = notifications(0);
        panel.render(&store);
        panel.state.scroll_sublist(100);
        panel.render(&store);
        assert!(panel
            .state
            .hit_zones
            .iter()
            .any(|(_, hit)| *hit == QuickSettingsHit::NetConnectWifi(11)));
    }

    #[test]
    fn a_failed_connection_asks_for_the_password_again() {
        let ap = |ssid: &str, security: &str| WifiNetwork {
            ssid: ssid.into(),
            bssid: String::new(),
            signal: 70,
            security: security.into(),
            in_use: false,
            saved: true,
            freq_mhz: 5180,
        };
        let mut qs = QuickSettingsState::new();
        qs.net_snapshot.wifi_networks = vec![
            ap("Home", "WPA2"),
            ap("Cafe", ""),
            ap("Work", "WPA2 802.1X"),
        ];
        // The user has left the page.
        qs.ask_wifi_password_after_failure("Home");
        assert_eq!(qs.net_pw_ssid, None);

        qs.view = QuickSettingsView::Network;
        // No key to ask for.
        for ssid in ["Cafe", "Work", "Gone"] {
            qs.ask_wifi_password_after_failure(ssid);
            assert_eq!(qs.net_pw_ssid, None, "{ssid}");
        }
        qs.net_pw_reveal = true;
        qs.ask_wifi_password_after_failure("Home");
        assert_eq!(qs.net_pw_ssid.as_deref(), Some("Home"));
        assert!(qs.net_pw_retry && !qs.net_pw_reveal);
        // A password that is being typed is left alone.
        qs.ask_wifi_password("Other".into(), false);
        qs.net_pw_input.push('x');
        qs.ask_wifi_password_after_failure("Home");
        assert_eq!(qs.net_pw_ssid.as_deref(), Some("Other"));
        assert_eq!(qs.net_pw_input, "x");
    }
}
