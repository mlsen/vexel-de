use std::collections::HashMap;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tracing::{info, warn};
use vexel_protocol::{Appearance, Theme};
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};
use zbus::zvariant::Value;

use crate::taskbar::HitRect;
use crate::time::local_clock_strings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Low,
    Normal,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastHit {
    Action(u32),
    Dismiss(u32),
}

impl ToastHit {
    pub fn id(self) -> u32 {
        match self {
            ToastHit::Action(id) | ToastHit::Dismiss(id) => id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NotificationItem {
    pub id: u32,
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub urgency: Urgency,
    pub action: Option<(String, String)>,
    pub timestamp: String,
    pub created_at: Instant,
    pub expires_at: Instant,
    /// `expire_timeout == 0`: stays until dismissed, so no countdown bar (and no ticking).
    pub persistent: bool,
    pub toast_dismissed: bool,
}

#[derive(Debug)]
pub enum NotificationEvent {
    Added {
        id: u32,
        replaces_id: u32,
        app_name: String,
        summary: String,
        body: String,
        urgency: Urgency,
        action: Option<(String, String)>,
        timeout_ms: i32,
    },
    Closed {
        id: u32,
    },
}

struct DbusNotifyService {
    next_id: Arc<AtomicU32>,
    tx: Sender<NotificationEvent>,
    wake_tx: Option<UnixDatagram>,
}

impl DbusNotifyService {
    fn wake(&self) {
        if let Some(ref sock) = self.wake_tx {
            let _ = sock.send(&[1u8]);
        }
    }
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl DbusNotifyService {
    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "body".to_string(),
            "persistence".to_string(),
            "actions".to_string(),
        ]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "VEXEL Shell".to_string(),
            "VEXEL DE".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
            "1.2".to_string(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        _app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, Value<'_>>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        };

        let urgency = match hints.get("urgency").and_then(|v| u8::try_from(v).ok()) {
            Some(0) => Urgency::Low,
            Some(2) => Urgency::Critical,
            _ => Urgency::Normal,
        };

        // Security: never accept arbitrary command execution strings (`exec:` or `x-vexel-action-cmd`)
        // from untrusted public D-Bus `org.freedesktop.Notifications.Notify` callers.
        // Trusted actionable toasts (e.g. VEXEL Store updates) arrive exclusively over the local
        // UID-verified `vexel-shell` control socket (`notify_action`).
        let _ = actions;
        let action: Option<(String, String)> = None;

        let _ = self.tx.send(NotificationEvent::Added {
            id,
            replaces_id,
            app_name: app_name.to_string(),
            summary: summary.to_string(),
            body: body.to_string(),
            urgency,
            action,
            timeout_ms: expire_timeout,
        });
        self.wake();
        id
    }

    fn close_notification(&self, id: u32) {
        let _ = self.tx.send(NotificationEvent::Closed { id });
        self.wake();
    }
}

pub struct NotificationDaemonHandle {
    pub rx: Receiver<NotificationEvent>,
    pub wake_rx: Option<UnixDatagram>,
    next_id: Arc<AtomicU32>,
}

impl NotificationDaemonHandle {
    pub fn alloc_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Spawns the `org.freedesktop.Notifications` D-Bus service on a dedicated lightweight thread.
/// Gracefully stays quiet if another notification daemon (e.g. host Cinnamon in nested mode)
/// already owns the bus name; local control-socket notifications still work in that case!
pub fn start_notification_daemon() -> NotificationDaemonHandle {
    let (tx, rx) = mpsc::channel();
    let next_id = Arc::new(AtomicU32::new(1));

    let (wake_rx, wake_tx) = match UnixDatagram::pair() {
        Ok((r, w)) => {
            let _ = r.set_nonblocking(true);
            let _ = w.set_nonblocking(true);
            (Some(r), Some(w))
        }
        Err(_) => (None, None),
    };

    let svc = DbusNotifyService {
        next_id: next_id.clone(),
        tx,
        wake_tx,
    };

    thread::Builder::new()
        .name("vexel-notify-dbus".into())
        .spawn(move || {
            match zbus::blocking::connection::Builder::session()
                .and_then(|b| b.name("org.freedesktop.Notifications"))
                .and_then(|b| b.serve_at("/org/freedesktop/Notifications", svc))
                .and_then(|b| b.build())
            {
                Ok(_conn) => {
                    info!("registered D-Bus org.freedesktop.Notifications daemon");
                    loop {
                        thread::sleep(Duration::from_secs(3600));
                    }
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        "could not claim org.freedesktop.Notifications (likely nested under host DE); local control-socket notifications remain active"
                    );
                }
            }
        })
        .ok();

    NotificationDaemonHandle {
        rx,
        wake_rx,
        next_id,
    }
}

pub struct NotificationStore {
    pub items: Vec<NotificationItem>,
    pub dnd: bool,
    pub hovered_toast_id: Option<u32>,
    pub hit_zones: Vec<(HitRect, ToastHit)>,
    pub render_scale: f32,
    /// Countdown bars of the last render: `(id, full width px, drawn width px)`.
    bar_widths: Vec<(u32, i32, i32)>,
}

/// Fraction of the toast lifetime still remaining (1.0 = just shown, 0.0 = expiring).
fn remaining_frac(item: &NotificationItem, now: Instant) -> f32 {
    let total = item
        .expires_at
        .saturating_duration_since(item.created_at)
        .as_secs_f32()
        .max(0.1);
    let rem = item
        .expires_at
        .saturating_duration_since(now)
        .as_secs_f32()
        .clamp(0.0, total);
    (rem / total).clamp(0.0, 1.0)
}

fn bar_px(full_w: i32, frac: f32) -> i32 {
    (full_w as f32 * frac).round() as i32
}

impl NotificationStore {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            dnd: false,
            hovered_toast_id: None,
            hit_zones: Vec::new(),
            render_scale: 2.0,
            bar_widths: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push(
        &mut self,
        id: u32,
        replaces_id: u32,
        app_name: String,
        summary: String,
        body: String,
        urgency: Urgency,
        action: Option<(String, String)>,
        timeout_ms: i32,
    ) {
        let now = Instant::now();
        let dur = if timeout_ms == 0 {
            // Freedesktop spec: timeout == 0 means persistent until dismissed
            Duration::from_secs(3600)
        } else if timeout_ms > 0 {
            Duration::from_millis((timeout_ms as u64).clamp(1500, 15000))
        } else if urgency == Urgency::Critical {
            Duration::from_secs(10)
        } else if action.is_some() {
            Duration::from_secs(8)
        } else {
            Duration::from_secs(5)
        };
        let clean_body = strip_basic_markup(&body);
        let (ts, _) = local_clock_strings();

        let item = NotificationItem {
            id,
            app_name: if app_name.is_empty() {
                "VEXEL".to_string()
            } else {
                app_name
            },
            summary: if summary.is_empty() {
                vexel_i18n::t("shell.notification_default")
            } else {
                summary
            },
            body: clean_body,
            urgency,
            action,
            timestamp: ts,
            created_at: now,
            expires_at: now + dur,
            persistent: timeout_ms == 0,
            toast_dismissed: self.dnd && urgency != Urgency::Critical,
        };

        if replaces_id != 0 {
            self.items.retain(|n| n.id != replaces_id);
        }
        self.items.insert(0, item);
        if self.items.len() > 24 {
            self.items.truncate(24);
        }
    }

    pub fn close(&mut self, id: u32) -> bool {
        let before = self.items.len();
        self.items.retain(|n| n.id != id);
        self.items.len() != before
    }

    pub fn dismiss_toast(&mut self, id: u32) -> bool {
        if let Some(item) = self.items.iter_mut().find(|n| n.id == id) {
            if !item.toast_dismissed {
                item.toast_dismissed = true;
                return true;
            }
        }
        false
    }

    pub fn clear_all(&mut self) {
        self.items.clear();
    }

    pub fn active_toasts(&self) -> Vec<&NotificationItem> {
        let now = Instant::now();
        self.items
            .iter()
            .filter(|n| !n.toast_dismissed && n.expires_at > now)
            .take(3)
            .collect()
    }

    /// Whether any visible toast shows a countdown bar (i.e. needs periodic ticks).
    pub fn has_timed_toasts(&self) -> bool {
        self.active_toasts().iter().any(|n| !n.persistent)
    }

    /// Time until the earliest visible toast expires (for the poll timeout).
    pub fn until_next_expiry(&self) -> Option<Duration> {
        let now = Instant::now();
        self.active_toasts()
            .iter()
            .map(|n| n.expires_at.saturating_duration_since(now))
            .min()
    }

    /// `true` if a countdown bar would be drawn at least 1 px shorter/longer than in the last
    /// render (or a timed toast has not been rendered yet).
    pub fn progress_bars_changed(&self) -> bool {
        let now = Instant::now();
        self.active_toasts()
            .iter()
            .filter(|n| !n.persistent)
            .any(
                |n| match self.bar_widths.iter().find(|(id, _, _)| *id == n.id) {
                    Some(&(_, full_w, drawn)) => bar_px(full_w, remaining_frac(n, now)) != drawn,
                    None => true,
                },
            )
    }

    pub fn expire_toasts(&mut self) -> bool {
        // Hover-to-pause: extend expiration while user is hovering a toast so it never
        // disappears underneath their pointer while reading!
        let now = Instant::now();
        if let Some(hid) = self.hovered_toast_id {
            if let Some(item) = self
                .items
                .iter_mut()
                .find(|n| n.id == hid && !n.toast_dismissed)
            {
                if item.expires_at < now + Duration::from_secs(2) {
                    item.expires_at = now + Duration::from_secs(2);
                }
            }
        }
        let mut changed = false;
        for n in &mut self.items {
            if self.hovered_toast_id == Some(n.id) {
                continue;
            }
            if !n.toast_dismissed && n.expires_at <= now {
                n.toast_dismissed = true;
                changed = true;
            }
        }
        changed
    }

    pub fn action_cmd_for(&self, id: u32) -> Option<String> {
        self.items
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.action.as_ref().map(|(_, cmd)| cmd.clone()))
    }

    pub fn hit_test_toast(&self, px: f64, py: f64) -> Option<ToastHit> {
        let s = self.render_scale as f64;
        for (rect, hit) in &self.hit_zones {
            if rect.contains(px * s, py * s) {
                return Some(*hit);
            }
        }
        None
    }

    pub fn desired_toast_surface_size(&self) -> Option<(u32, u32)> {
        let active = self.active_toasts();
        if active.is_empty() {
            return None;
        }
        let gap: u32 = vexel_ui::scale_logical_u32(8);
        let mut total_h: u32 = 0;
        for (i, item) in active.iter().enumerate() {
            let h = if item.action.is_some() { 104 } else { 82 };
            total_h += vexel_ui::scale_logical_u32(h);
            if i + 1 < active.len() {
                total_h += gap;
            }
        }
        Some((vexel_ui::scale_logical_u32(360), total_h))
    }

    pub fn render_toasts(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        theme: &Theme,
        buf_scale: f32,
    ) {
        self.hit_zones.clear();
        self.bar_widths.clear();
        self.render_scale = buf_scale;
        let s = vexel_ui::ui_layout_scale(buf_scale);

        canvas.clear(Color::TRANSPARENT);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 248));
        let border = if is_fluent {
            Color::rgba(158, 184, 236, 72)
        } else {
            Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let err = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));

        let card_bg = if is_fluent {
            bg.with_alpha(222)
        } else if theme.meta.appearance == Appearance::Light {
            bg.with_alpha(248)
        } else {
            bg.with_alpha(244)
        };

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let title_sz = (theme.typography.base_size * s * 0.96).clamp(12.0, 40.0);
        let body_sz = (theme.typography.base_size * s * 0.86).clamp(10.5, 36.0);
        let meta_sz = (theme.typography.base_size * s * 0.76).clamp(9.5, 30.0);

        let w = canvas.width() as i32;
        let gap = (8.0 * s).round() as i32;
        let radius = (theme.geometry.popover_radius.max(6) as f32) * s;
        let pad = (12.0 * s).round() as i32;

        let now = Instant::now();
        let toasts: Vec<NotificationItem> = self
            .items
            .iter()
            .filter(|n| !n.toast_dismissed && n.expires_at > now)
            .take(3)
            .cloned()
            .collect();

        let mut y = 0i32;
        for item in &toasts {
            let card_h = if item.action.is_some() {
                (104.0 * s).round() as i32
            } else {
                (82.0 * s).round() as i32
            };
            let rect = HitRect {
                x: 0,
                y,
                w,
                h: card_h,
            };

            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                radius,
                card_bg,
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                radius,
                (1.0 * s).max(1.0),
                border,
            );

            // Left urgency stripe
            let stripe_col = match item.urgency {
                Urgency::Critical => err,
                Urgency::Normal => accent,
                Urgency::Low => text_mut,
            };
            let stripe_w = (4.0 * s).round();
            canvas.fill_rounded_rect(
                (3.0 * s).round(),
                y as f32 + (8.0 * s),
                stripe_w,
                card_h as f32 - (16.0 * s),
                stripe_w * 0.5,
                stripe_col,
            );

            let content_x = pad + (6.0 * s).round() as i32;
            let content_w = (w - content_x - pad - (20.0 * s).round() as i32).max(40);

            // Top row: app name + timestamp + dismiss "×"
            let meta_h = (18.0 * s).round() as i32;
            let meta_y = y + (8.0 * s).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                &item.app_name,
                content_x,
                meta_y,
                content_w - (48.0 * s).round() as i32,
                meta_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: meta_sz,
                    bold: true,
                    color: stripe_col,
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                &item.timestamp,
                content_x + content_w - (46.0 * s).round() as i32,
                meta_y,
                (44.0 * s).round() as i32,
                meta_h,
                TextStyle {
                    font_family: Some(&mono_font),
                    monospace: true,
                    size: meta_sz,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Right,
                },
            );
            let close_rect = HitRect {
                x: w - pad - (18.0 * s).round() as i32,
                y: meta_y - (2.0 * s).round() as i32,
                w: (20.0 * s).round() as i32,
                h: meta_h + (4.0 * s).round() as i32,
            };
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
            self.hit_zones
                .push((close_rect, ToastHit::Dismiss(item.id)));

            // Summary
            let sum_y = meta_y + meta_h + (2.0 * s).round() as i32;
            let sum_h = (22.0 * s).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                &item.summary,
                content_x,
                sum_y,
                content_w + (12.0 * s).round() as i32,
                sum_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: title_sz,
                    bold: true,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );

            // Body
            if !item.body.is_empty() {
                let body_y = sum_y + sum_h;
                let body_h = (20.0 * s).round() as i32;
                text.draw_text_ellipsized(
                    canvas,
                    &item.body,
                    content_x,
                    body_y,
                    content_w + (12.0 * s).round() as i32,
                    body_h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: body_sz,
                        bold: false,
                        color: text_sec,
                        align: TextAlign::Left,
                    },
                );
            }

            // Action pill button (if actionable notification)
            if let Some((ref label, _)) = item.action {
                let btn_h = (22.0 * s).round() as i32;
                let btn_y = y + card_h - (10.0 * s).round() as i32 - btn_h;
                let btn_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: meta_sz,
                    bold: true,
                    color: accent,
                    align: TextAlign::Center,
                };
                let label_w = text.measure_width(label, btn_style).ceil() as i32;
                let btn_w = (label_w + (20.0 * s).round() as i32)
                    .clamp((68.0 * s).round() as i32, content_w);
                let btn_rect = HitRect {
                    x: w - pad - btn_w,
                    y: btn_y,
                    w: btn_w,
                    h: btn_h,
                };
                canvas.fill_rounded_rect(
                    btn_rect.x as f32,
                    btn_rect.y as f32,
                    btn_rect.w as f32,
                    btn_rect.h as f32,
                    (4.0 * s).clamp(3.0, 7.0),
                    accent.with_alpha(40),
                );
                canvas.stroke_rounded_rect(
                    btn_rect.x as f32,
                    btn_rect.y as f32,
                    btn_rect.w as f32,
                    btn_rect.h as f32,
                    (4.0 * s).clamp(3.0, 7.0),
                    (1.0 * s).max(1.0),
                    accent,
                );
                text.draw_text(
                    canvas, label, btn_rect.x, btn_rect.y, btn_rect.w, btn_rect.h, btn_style,
                );
                self.hit_zones.push((btn_rect, ToastHit::Action(item.id)));
            }

            // Subtle remaining-time progress line along bottom (not for persistent toasts)
            if !item.persistent {
                let full_w = w - content_x - pad;
                let bar_w = bar_px(full_w, remaining_frac(item, now));
                self.bar_widths.push((item.id, full_w, bar_w));
                let bar_h = (2.0 * s).max(2.0);
                canvas.fill_rounded_rect(
                    content_x as f32,
                    (y + card_h) as f32 - (5.0 * s),
                    bar_w as f32,
                    bar_h,
                    bar_h * 0.5,
                    stripe_col.with_alpha(150),
                );
            }

            let card_hit = if item.action.is_some() {
                ToastHit::Action(item.id)
            } else {
                ToastHit::Dismiss(item.id)
            };
            self.hit_zones.push((rect, card_hit));
            y += card_h + gap;
        }
    }
}

fn strip_basic_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        // Only strip actual HTML/Pango tags (`<tag>` / `</tag>`), never bare `<` like "CPU < 50%"!
        if ch == '<' {
            if let Some(next) = chars.get(i + 1) {
                if next.is_ascii_alphabetic() || *next == '/' || *next == '!' {
                    if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '>') {
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
        }
        if ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            out.push(ch);
        }
        i += 1;
    }
    // Decode &amp; LAST so &amp;lt; becomes &lt; instead of double-unescaping into <
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}
