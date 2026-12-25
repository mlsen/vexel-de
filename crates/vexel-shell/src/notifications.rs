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
use zbus::fdo::RequestNameFlags;
use zbus::object_server::SignalEmitter;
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
    /// One of the buttons, counted from 0 (see [`NotificationItem::button_labels`]).
    Action(u32, usize),
    /// The card itself when the sender offers a `default` action.
    Default(u32),
    Dismiss(u32),
}

impl ToastHit {
    pub fn id(self) -> u32 {
        match self {
            ToastHit::Action(id, _) | ToastHit::Default(id) | ToastHit::Dismiss(id) => id,
        }
    }
}

/// `NotificationClosed` reasons of the Desktop Notifications Specification.
pub const CLOSED_EXPIRED: u32 = 1;
pub const CLOSED_DISMISSED: u32 = 2;
pub const CLOSED_BY_CALL: u32 = 3;
pub const CLOSED_UNDEFINED: u32 = 4;

/// Key of the action a sender expects when the notification itself is clicked.
const DEFAULT_ACTION_KEY: &str = "default";

const MAX_APP_NAME_CHARS: usize = 64;
const MAX_SUMMARY_CHARS: usize = 256;
const MAX_BODY_CHARS: usize = 1024;
const MAX_BODY_LINES: usize = 40;
const MAX_ACTION_LABEL_CHARS: usize = 40;
const MAX_ACTION_KEY_BYTES: usize = 256;
const MAX_DBUS_ACTIONS: usize = 8;
/// Notifications kept in the notification center.
const MAX_ITEMS: usize = 24;
/// Upper bound for a text taken over from a `Notify` call before it is cleaned up
/// (a D-Bus message may carry many megabytes).
const MAX_INPUT_BYTES: usize = 16 * 1024;

/// A signal the D-Bus service owes the sender of a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifySignal {
    Closed {
        id: u32,
        reason: u32,
    },
    /// Goes out right before `ActionInvoked`: with it the sender may raise its window.
    ActivationToken {
        id: u32,
        token: String,
    },
    ActionInvoked {
        id: u32,
        key: String,
    },
}

/// Puts an activation token in front of every action the user chose. Without a token
/// (`create` fails) the sender still learns about the action.
pub fn with_activation_tokens(
    signals: Vec<NotifySignal>,
    mut create: impl FnMut() -> Option<String>,
) -> Vec<NotifySignal> {
    let mut out = Vec::with_capacity(signals.len() + 1);
    for sig in signals {
        if let NotifySignal::ActionInvoked { id, .. } = &sig {
            if let Some(token) = create() {
                out.push(NotifySignal::ActivationToken { id: *id, token });
            }
        }
        out.push(sig);
    }
    out
}

#[derive(Debug, Clone)]
pub struct NotificationItem {
    pub id: u32,
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub urgency: Urgency,
    /// Trusted `(label, shell command)` action; only ever set over the local control socket.
    pub action: Option<(String, String)>,
    /// `(key, label)` actions offered over D-Bus. Invoking one only sends `ActionInvoked`
    /// back to the sender — nothing from an untrusted caller is ever executed.
    pub dbus_actions: Vec<(String, String)>,
    /// Arrived over D-Bus: the sender is owed `NotificationClosed` once it leaves the store.
    pub from_dbus: bool,
    /// `transient` hint: shown as a toast only, never kept in the notification center.
    pub transient: bool,
    pub timestamp: String,
    pub created_at: Instant,
    /// When the toast goes away on its own, unless it is `persistent`.
    pub expires_at: Instant,
    /// `expire_timeout == 0`: stays until dismissed, so no countdown bar (and no ticking).
    pub persistent: bool,
    pub toast_dismissed: bool,
}

impl NotificationItem {
    /// Whether the toast is still up at `now`. Persistent ones stay until they are dismissed.
    fn toast_visible(&self, now: Instant) -> bool {
        !self.toast_dismissed && (self.persistent || self.expires_at > now)
    }

    fn dbus_default_action(&self) -> Option<&str> {
        self.dbus_actions
            .iter()
            .map(|(key, _)| key.as_str())
            .find(|key| *key == DEFAULT_ACTION_KEY)
    }

    /// D-Bus actions that are not the implicit `default` one, each shown as a button.
    fn dbus_button_actions(&self) -> impl Iterator<Item = &(String, String)> {
        self.dbus_actions
            .iter()
            .filter(|(key, label)| key != DEFAULT_ACTION_KEY && !label.is_empty())
    }

    /// Labels of the buttons; [`ToastHit::Action`] names them by their place in here.
    pub fn button_labels(&self) -> Vec<&str> {
        match &self.action {
            Some((label, _)) => vec![label.as_str()],
            None => self
                .dbus_button_actions()
                .map(|(_, label)| label.as_str())
                .collect(),
        }
    }

    /// Whether clicking the notification itself does something besides dismissing it.
    pub fn is_activatable(&self) -> bool {
        self.action.is_some() || self.dbus_default_action().is_some()
    }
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
        actions: Vec<(String, String)>,
        transient: bool,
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

/// Pairs the flat `[key, label, key, label, …]` list of `Notify` (bounded: the list comes
/// from another program).
fn parse_dbus_actions(flat: &[String]) -> Vec<(String, String)> {
    flat.as_chunks::<2>()
        .0
        .iter()
        .filter(|pair| !pair[0].is_empty() && pair[0].len() <= MAX_ACTION_KEY_BYTES)
        .take(MAX_DBUS_ACTIONS)
        .map(|pair| {
            (
                pair[0].clone(),
                single_line(&pair[1], MAX_ACTION_LABEL_CHARS),
            )
        })
        .collect()
}

/// Longest prefix of `input` with at most `max_bytes` bytes that ends on a char boundary.
fn clip_bytes(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

/// Collapses control characters (line breaks, tabs, escapes) to spaces and caps the length
/// so a single line of foreign text cannot blow up layout or memory.
fn single_line(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_chars * 4));
    for (count, ch) in input.trim().chars().enumerate() {
        if count == max_chars {
            out.push('…');
            break;
        }
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    out
}

/// Like [`single_line`], but keeps line breaks (without empty lines).
fn multi_line(input: &str, max_chars: usize) -> String {
    let lines = input
        .split(['\n', '\r'])
        .map(|line| single_line(line, usize::MAX / 8))
        .filter(|line| !line.is_empty());
    let mut out = String::new();
    for (idx, line) in lines.enumerate() {
        if idx > 0 {
            out.push(if idx < MAX_BODY_LINES { '\n' } else { ' ' });
        }
        out.push_str(&line);
    }
    if let Some((end, _)) = out.char_indices().nth(max_chars) {
        out.truncate(end);
        out.push('…');
    }
    out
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
            "body-markup".to_string(),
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
            // A client may still hold an id from before a shell restart: keep the counter
            // ahead of it, or a later notification would be handed the same id.
            self.next_id
                .fetch_max(replaces_id.saturating_add(1), Ordering::Relaxed);
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        };

        let urgency = match hints.get("urgency").and_then(|v| u8::try_from(v).ok()) {
            Some(0) => Urgency::Low,
            Some(2) => Urgency::Critical,
            _ => Urgency::Normal,
        };

        let transient = hints
            .get("transient")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);

        // Security: never accept arbitrary command execution strings (`exec:` or `x-vexel-action-cmd`)
        // from untrusted public D-Bus `org.freedesktop.Notifications.Notify` callers.
        // Trusted actionable toasts (e.g. VEXEL Store updates) arrive exclusively over the local
        // UID-verified `vexel-shell` control socket (`notify_action`). D-Bus actions are opaque
        // keys that are only ever reported back to the sender via `ActionInvoked`.
        let _ = self.tx.send(NotificationEvent::Added {
            id,
            replaces_id,
            app_name: clip_bytes(app_name, MAX_INPUT_BYTES).to_string(),
            summary: clip_bytes(summary, MAX_INPUT_BYTES).to_string(),
            body: clip_bytes(body, MAX_INPUT_BYTES).to_string(),
            urgency,
            actions: parse_dbus_actions(&actions),
            transient,
            timeout_ms: expire_timeout,
        });
        self.wake();
        id
    }

    fn close_notification(&self, id: u32) {
        let _ = self.tx.send(NotificationEvent::Closed { id });
        self.wake();
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn activation_token(
        emitter: &SignalEmitter<'_>,
        id: u32,
        activation_token: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";

pub struct NotificationDaemonHandle {
    pub rx: Receiver<NotificationEvent>,
    pub wake_rx: Option<UnixDatagram>,
    next_id: Arc<AtomicU32>,
    signal_tx: Sender<NotifySignal>,
}

impl NotificationDaemonHandle {
    pub fn alloc_id(&self) -> u32 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Hands `NotificationClosed` / `ActionInvoked` signals to the D-Bus thread (never blocks
    /// the UI; a no-op while another daemon owns the bus name).
    pub fn emit(&self, signals: Vec<NotifySignal>) {
        for sig in signals {
            let _ = self.signal_tx.send(sig);
        }
    }
}

/// Claims a session bus name for good: neither taken from its owner nor given up to a shell
/// started later (a nested session, which would leave nobody behind when it ends). A shell
/// that was just replaced may take a moment to let go of it.
pub(crate) fn claim_bus_name(conn: &zbus::blocking::Connection, name: &str) -> zbus::Result<()> {
    const ATTEMPTS: u32 = 10;
    let mut attempt = 1;
    loop {
        match conn.request_name_with_flags(name, RequestNameFlags::DoNotQueue.into()) {
            Err(zbus::Error::NameTaken) if attempt < ATTEMPTS => {
                attempt += 1;
                thread::sleep(Duration::from_millis(100));
            }
            res => return res.map(|_| ()),
        }
    }
}

/// Spawns the `org.freedesktop.Notifications` D-Bus service on a dedicated lightweight thread.
/// Gracefully stays quiet if another notification daemon (e.g. host Cinnamon in nested mode)
/// already owns the bus name; local control-socket notifications still work in that case!
pub fn start_notification_daemon() -> NotificationDaemonHandle {
    let (tx, rx) = mpsc::channel();
    let (signal_tx, signal_rx) = mpsc::channel::<NotifySignal>();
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
                .and_then(|b| b.serve_at(NOTIFY_PATH, svc))
                .and_then(|b| b.build())
                .and_then(|conn| claim_bus_name(&conn, "org.freedesktop.Notifications").map(|()| conn))
            {
                Ok(conn) => {
                    info!("registered D-Bus org.freedesktop.Notifications daemon");
                    let iface = conn
                        .object_server()
                        .interface::<_, DbusNotifyService>(NOTIFY_PATH);
                    // Blocks on the channel (no idle wake-ups); ends with the shell.
                    for sig in signal_rx {
                        let Ok(iface) = &iface else {
                            continue;
                        };
                        let emitter = iface.signal_emitter();
                        let res = zbus::block_on(async {
                            match &sig {
                                NotifySignal::Closed { id, reason } => {
                                    DbusNotifyService::notification_closed(emitter, *id, *reason)
                                        .await
                                }
                                NotifySignal::ActivationToken { id, token } => {
                                    DbusNotifyService::activation_token(emitter, *id, token).await
                                }
                                NotifySignal::ActionInvoked { id, key } => {
                                    DbusNotifyService::action_invoked(emitter, *id, key).await
                                }
                            }
                        });
                        if let Err(err) = res {
                            warn!(error = %err, "could not emit notification signal");
                        }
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
        signal_tx,
    }
}

/// Toast width and the width of its body text (layout units).
const TOAST_W: u32 = 360;
const TOAST_BODY_W: f32 = 322.0;
/// Lines of body text a toast shows; the notification center has the rest.
const TOAST_BODY_LINES: i32 = 4;
pub const BODY_LINE_SPACING: f32 = 1.3;
/// Height of an action button (layout units).
pub const BUTTON_H: f32 = 22.0;
/// Action buttons next to each other.
pub const BUTTONS_PER_ROW: usize = 3;

struct ToastText {
    id: u32,
    body: String,
    lines: i32,
}

fn toast_body_size(theme: &Theme, s: f32) -> f32 {
    (theme.typography.base_size * s * 0.86).clamp(10.5, 36.0)
}

/// Line height of `TextEngine::draw_text_wrapped` with [`BODY_LINE_SPACING`].
fn wrapped_line_px(size: f32) -> i32 {
    (size.max(8.0) * BODY_LINE_SPACING).ceil() as i32
}

/// Shortens `body` so that it takes at most `max_lines` lines, and counts them.
fn fit_lines(
    text: &mut TextEngine,
    body: &str,
    max_w: i32,
    max_lines: i32,
    style: TextStyle<'_>,
) -> (String, i32) {
    let line_h = wrapped_line_px(style.size);
    let mut lines =
        |t: &str| (text.measure_wrapped_height(t, max_w, BODY_LINE_SPACING, style) / line_h).max(1);
    let all = lines(body);
    if all <= max_lines {
        return (body.to_string(), all);
    }
    let cut = |chars: usize| {
        let short: String = body.chars().take(chars).collect();
        format!("{}…", short.trim_end())
    };
    // The longest beginning that fits lies in fits..too_long.
    let (mut fits, mut too_long) = (0, body.chars().count());
    while too_long - fits > 1 {
        let mid = (fits + too_long) / 2;
        if lines(&cut(mid)) <= max_lines {
            fits = mid;
        } else {
            too_long = mid;
        }
    }
    (cut(fits), max_lines)
}

/// Draws the buttons of a notification in a row that ends at `right`, the first one
/// emphasized. Returns where they are.
#[allow(clippy::too_many_arguments)]
pub fn draw_action_buttons(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    theme: &Theme,
    labels: &[&str],
    right: i32,
    y: i32,
    max_w: i32,
    s: f32,
    hovered: Option<usize>,
) -> Vec<HitRect> {
    let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
    let border = Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255));
    let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
    let ui_font = theme.typography.ui_font.clone();
    let style = |primary: bool| TextStyle {
        font_family: Some(&ui_font),
        monospace: false,
        size: (theme.typography.base_size * s * 0.76).clamp(9.5, 30.0),
        bold: true,
        color: if primary { accent } else { text_pri },
        align: TextAlign::Center,
    };
    let count = labels.len().max(1) as i32;
    let gap = (6.0 * s).round() as i32;
    let pad = (10.0 * s).round() as i32;
    let mut widths: Vec<i32> = labels
        .iter()
        .map(|l| {
            let label_w = text.measure_width(l, style(true)).ceil() as i32;
            (label_w + 2 * pad).max((68.0 * s).round() as i32)
        })
        .collect();
    let gaps = gap * (count - 1);
    if widths.iter().sum::<i32>() + gaps > max_w {
        let share = (max_w - gaps) / count;
        // Short labels leave the long ones what they do not need.
        let spare: i32 = widths.iter().map(|w| (share - w).max(0)).sum();
        let long = widths.iter().filter(|w| **w > share).count().max(1) as i32;
        for w in &mut widths {
            if *w > share {
                *w = (*w).min(share + spare / long);
            }
        }
    }

    let radius = (4.0 * s).clamp(3.0, 7.0);
    let mut x = right - widths.iter().sum::<i32>() - gaps;
    let mut rects = Vec::with_capacity(labels.len());
    for (idx, (label, btn_w)) in labels.iter().zip(widths).enumerate() {
        let rect = HitRect {
            x,
            y,
            w: btn_w,
            h: (BUTTON_H * s).round() as i32,
        };
        let primary = idx == 0;
        let (rx, ry, rw, rh) = (rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32);
        let fill = match (primary, hovered == Some(idx)) {
            (true, false) => accent.with_alpha(40),
            (true, true) => accent.with_alpha(80),
            (false, false) => text_pri.with_alpha(14),
            (false, true) => text_pri.with_alpha(36),
        };
        canvas.fill_rounded_rect(rx, ry, rw, rh, radius, fill);
        canvas.stroke_rounded_rect(
            rx,
            ry,
            rw,
            rh,
            radius,
            (1.0 * s).max(1.0),
            if primary { accent } else { border },
        );
        let inner = pad / 2;
        text.draw_text_ellipsized(
            canvas,
            label,
            rect.x + inner,
            rect.y,
            rect.w - 2 * inner,
            rect.h,
            style(primary),
        );
        x += btn_w + gap;
        rects.push(rect);
    }
    rects
}

pub struct NotificationStore {
    pub items: Vec<NotificationItem>,
    pub dnd: bool,
    toast_pointer: Option<(f64, f64)>,
    pub hit_zones: Vec<(HitRect, ToastHit)>,
    pub render_scale: f32,
    /// Countdown bars of the last render: `(id, full width px, drawn width px)`.
    bar_widths: Vec<(u32, i32, i32)>,
    /// Bodies of the visible toasts as they fit, see [`Self::desired_toast_surface_size`].
    toast_texts: Vec<ToastText>,
    /// Signals owed to D-Bus senders, collected until [`Self::take_signals`].
    signals: Vec<NotifySignal>,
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

fn visible_toasts(
    items: &[NotificationItem],
    now: Instant,
) -> impl Iterator<Item = &NotificationItem> {
    items.iter().filter(move |n| n.toast_visible(now)).take(3)
}

impl NotificationStore {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            dnd: false,
            toast_pointer: None,
            hit_zones: Vec::new(),
            render_scale: 2.0,
            bar_widths: Vec::new(),
            toast_texts: Vec::new(),
            signals: Vec::new(),
        }
    }

    /// Adds a trusted local notification (control socket); `action` is `(label, command)`.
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
        self.insert(
            id,
            replaces_id,
            app_name,
            summary,
            body,
            urgency,
            action,
            Vec::new(),
            false,
            false,
            timeout_ms,
        );
    }

    /// Applies a request of the D-Bus service. Returns `true` if the store changed.
    pub fn apply_event(&mut self, event: NotificationEvent) -> bool {
        match event {
            NotificationEvent::Added {
                id,
                replaces_id,
                app_name,
                summary,
                body,
                urgency,
                actions,
                transient,
                timeout_ms,
            } => {
                self.insert(
                    id,
                    replaces_id,
                    app_name,
                    summary,
                    body,
                    urgency,
                    None,
                    actions,
                    true,
                    transient,
                    timeout_ms,
                );
                true
            }
            NotificationEvent::Closed { id } => self.remove(id, CLOSED_BY_CALL),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        &mut self,
        id: u32,
        replaces_id: u32,
        app_name: String,
        summary: String,
        body: String,
        urgency: Urgency,
        action: Option<(String, String)>,
        dbus_actions: Vec<(String, String)>,
        from_dbus: bool,
        transient: bool,
        timeout_ms: i32,
    ) {
        let now = Instant::now();
        // Freedesktop spec: timeout == 0 never expires, and critical notifications must not
        // time out on their own either (they stay until the user dismisses them).
        let persistent = timeout_ms == 0 || (timeout_ms < 0 && urgency == Urgency::Critical);
        let has_button = action.is_some()
            || dbus_actions
                .iter()
                .any(|(key, label)| key != DEFAULT_ACTION_KEY && !label.is_empty());
        let dur = if timeout_ms > 0 {
            Duration::from_millis((timeout_ms as u64).clamp(1500, 15000))
        } else if has_button {
            Duration::from_secs(8)
        } else {
            Duration::from_secs(5)
        };
        let (ts, _) = local_clock_strings();
        let app_name = single_line(&app_name, MAX_APP_NAME_CHARS);
        let summary = single_line(&summary, MAX_SUMMARY_CHARS);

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
            body: multi_line(&strip_basic_markup(&body), MAX_BODY_CHARS),
            urgency,
            action,
            dbus_actions,
            from_dbus,
            transient,
            timestamp: ts,
            created_at: now,
            expires_at: now + dur,
            persistent,
            toast_dismissed: self.dnd && urgency != Urgency::Critical,
        };

        // Replacing keeps the id alive: no `NotificationClosed` for the old content.
        self.items.retain(|n| n.id != id);
        if replaces_id != 0 {
            self.items.retain(|n| n.id != replaces_id);
        }
        self.items.insert(0, item);
        while self.items.len() > MAX_ITEMS {
            if let Some(old) = self.items.pop() {
                self.note_closed(&old, CLOSED_UNDEFINED);
            }
        }
    }

    fn note_closed(&mut self, item: &NotificationItem, reason: u32) {
        if item.from_dbus {
            self.signals.push(NotifySignal::Closed {
                id: item.id,
                reason,
            });
        }
    }

    fn remove(&mut self, id: u32, reason: u32) -> bool {
        let mut removed = false;
        while let Some(pos) = self.items.iter().position(|n| n.id == id) {
            let item = self.items.remove(pos);
            self.note_closed(&item, reason);
            removed = true;
        }
        removed
    }

    /// Signals that still have to go out over D-Bus (see `NotificationDaemonHandle::emit`).
    pub fn take_signals(&mut self) -> Vec<NotifySignal> {
        std::mem::take(&mut self.signals)
    }

    /// Removes a notification on the user's request.
    pub fn close(&mut self, id: u32) -> bool {
        self.remove(id, CLOSED_DISMISSED)
    }

    /// Hides the toast; the notification stays in the notification center unless it is
    /// `transient`.
    pub fn dismiss_toast(&mut self, id: u32) -> bool {
        let Some(item) = self.items.iter_mut().find(|n| n.id == id) else {
            return false;
        };
        if item.transient {
            return self.remove(id, CLOSED_DISMISSED);
        }
        if item.toast_dismissed {
            return false;
        }
        item.toast_dismissed = true;
        true
    }

    pub fn clear_all(&mut self) {
        for item in std::mem::take(&mut self.items) {
            self.note_closed(&item, CLOSED_DISMISSED);
        }
    }

    /// The user clicked an action button (`ToastHit::Action`) or the notification itself
    /// (`ToastHit::Default`). Removes the notification and returns the trusted shell command
    /// to run, if it carries one; D-Bus senders get `ActionInvoked` instead.
    pub fn activate(&mut self, hit: ToastHit) -> Option<String> {
        let id = hit.id();
        let item = self.items.iter().find(|n| n.id == id)?;
        let cmd = item.action.as_ref().map(|(_, cmd)| cmd.clone());
        if cmd.is_none() && item.from_dbus {
            let key = match hit {
                ToastHit::Action(_, idx) => item
                    .dbus_button_actions()
                    .nth(idx)
                    .map(|(key, _)| key.as_str()),
                ToastHit::Default(_) => item.dbus_default_action(),
                ToastHit::Dismiss(_) => None,
            };
            if let Some(key) = key {
                self.signals.push(NotifySignal::ActionInvoked {
                    id,
                    key: key.to_string(),
                });
            }
        }
        self.remove(id, CLOSED_DISMISSED);
        cmd
    }

    /// Whether any visible toast shows a countdown bar (i.e. needs periodic ticks).
    pub fn has_timed_toasts(&self) -> bool {
        visible_toasts(&self.items, Instant::now()).any(|n| !n.persistent)
    }

    /// Time until the earliest toast expires (for the poll timeout).
    pub fn until_next_expiry(&self) -> Option<Duration> {
        let now = Instant::now();
        // Transient items behind three persistent cards must still be closed on time.
        self.items
            .iter()
            .filter(|n| !n.toast_dismissed && !n.persistent)
            .map(|n| n.expires_at.saturating_duration_since(now))
            .min()
    }

    /// `true` if a countdown bar would be drawn at least 1 px shorter/longer than in the last
    /// render (or a timed toast has not been rendered yet).
    pub fn progress_bars_changed(&self) -> bool {
        let now = Instant::now();
        visible_toasts(&self.items, now)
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
        // Reuse the last rendered hit map. Cards can move under a stationary pointer.
        let hovered = self
            .toast_pointer
            .and_then(|(x, y)| self.hit_test_toast(x, y))
            .map(ToastHit::id);
        if let Some(hid) = hovered {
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
            if !n.toast_dismissed && !n.toast_visible(now) {
                n.toast_dismissed = true;
                changed = true;
            }
        }
        // Transient notifications never enter the notification center: once their toast is
        // gone (expired, or suppressed by do-not-disturb) they are closed for good.
        let gone: Vec<u32> = self
            .items
            .iter()
            .filter(|n| n.transient && n.toast_dismissed)
            .map(|n| n.id)
            .collect();
        for id in gone {
            changed |= self.remove(id, CLOSED_EXPIRED);
        }
        changed
    }

    /// The surface under the pointer is gone or about to be replaced. No leave event follows
    /// for it, so a toast that was held up by the pointer has to be let go here.
    pub fn forget_hover(&mut self) {
        self.toast_pointer = None;
    }

    pub fn hover_toast_at(&mut self, pos: (f64, f64)) {
        self.toast_pointer = Some(pos);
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

    /// Wraps the texts of the visible toasts and returns the size of the surface for them.
    pub fn desired_toast_surface_size(
        &mut self,
        text: &mut TextEngine,
        theme: &Theme,
    ) -> Option<(u32, u32)> {
        // Which words fit on a line does not depend on the scale; a little is kept free for
        // the rounding of glyph sizes.
        let s = vexel_ui::ui_layout_scale(2.0);
        let max_w = (TOAST_BODY_W * s * 0.98) as i32;
        let ui_font = theme.typography.ui_font.clone();
        let style = TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: toast_body_size(theme, s),
            bold: false,
            color: Color::WHITE,
            align: TextAlign::Left,
        };
        let now = Instant::now();
        let texts: Vec<ToastText> = visible_toasts(&self.items, now)
            .map(|item| {
                let (body, lines) = fit_lines(text, &item.body, max_w, TOAST_BODY_LINES, style);
                ToastText {
                    id: item.id,
                    body,
                    lines,
                }
            })
            .collect();
        self.toast_texts = texts;

        if self.toast_texts.is_empty() {
            return None;
        }
        let gap: u32 = vexel_ui::scale_logical_u32(8);
        let mut total_h: u32 = 0;
        for (i, item) in visible_toasts(&self.items, now).enumerate() {
            total_h += vexel_ui::scale_logical_u32(self.toast_card_height(item, theme));
            if i > 0 {
                total_h += gap;
            }
        }
        Some((vexel_ui::scale_logical_u32(TOAST_W), total_h))
    }

    /// Height of a toast in layout units.
    fn toast_card_height(&self, item: &NotificationItem, theme: &Theme) -> u32 {
        let lines = self
            .toast_texts
            .iter()
            .find(|t| t.id == item.id)
            .map_or(1, |t| t.lines);
        let s = vexel_ui::ui_layout_scale(1.0);
        let line = wrapped_line_px(toast_body_size(theme, s)) as f32 / s;
        let buttons = if item.action.is_some() || item.dbus_button_actions().next().is_some() {
            BUTTON_H as u32
        } else {
            0
        };
        82 + ((lines - 1) as f32 * line).ceil() as u32 + buttons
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
        let body_sz = toast_body_size(theme, s);
        let meta_sz = (theme.typography.base_size * s * 0.76).clamp(9.5, 30.0);

        let w = canvas.width() as i32;
        let gap = (8.0 * s).round() as i32;
        let radius = (theme.geometry.popover_radius.max(6) as f32) * s;
        let pad = (12.0 * s).round() as i32;

        let now = Instant::now();
        let mut y = 0i32;
        for item in visible_toasts(&self.items, now) {
            let card_h = (self.toast_card_height(item, theme) as f32 * s).round() as i32;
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
            let (body, lines) = match self.toast_texts.iter().find(|t| t.id == item.id) {
                Some(t) => (t.body.as_str(), t.lines),
                None => (item.body.as_str(), 1),
            };
            if !body.is_empty() {
                let body_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: body_sz,
                    bold: false,
                    color: text_sec,
                    align: TextAlign::Left,
                };
                let line_h = wrapped_line_px(body_sz);
                let body_y = sum_y + sum_h + (((20.0 * s) as i32 - line_h) / 2).max(0);
                text.draw_text_wrapped(
                    canvas,
                    body,
                    content_x,
                    body_y,
                    content_w + (12.0 * s).round() as i32,
                    lines * line_h,
                    BODY_LINE_SPACING,
                    body_style,
                );
            }

            // Action buttons
            let labels = item.button_labels();
            if !labels.is_empty() {
                let btn_y = y + card_h - ((10.0 + BUTTON_H) * s).round() as i32;
                let buttons = draw_action_buttons(
                    canvas,
                    text,
                    theme,
                    &labels[..labels.len().min(BUTTONS_PER_ROW)],
                    w - pad,
                    btn_y,
                    w - pad - content_x,
                    s,
                    None,
                );
                for (idx, rect) in buttons.into_iter().enumerate() {
                    self.hit_zones.push((rect, ToastHit::Action(item.id, idx)));
                }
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
                ToastHit::Action(item.id, 0)
            } else if item.is_activatable() {
                ToastHit::Default(item.id)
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
        if ch == '&' {
            // Every entity is decoded once: `&amp;lt;` is the text `&lt;`.
            let rest = &chars[i + 1..];
            if let Some(end) = rest.iter().take(10).position(|&c| c == ';') {
                let name: String = rest[..end].iter().collect();
                if let Some(decoded) = decode_entity(&name) {
                    out.push(decoded);
                    i += end + 2;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out.trim().to_string()
}

/// The character meant by `&name;`.
fn decode_entity(name: &str) -> Option<char> {
    match name {
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        "amp" => return Some('&'),
        _ => {}
    }
    let number = name.strip_prefix('#')?;
    let (digits, radix) = match number.strip_prefix(['x', 'X']) {
        Some(hex) => (hex, 16),
        None => (number, 10),
    };
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let ch = char::from_u32(u32::from_str_radix(digits, radix).ok()?)?;
    (!ch.is_control() || ch.is_whitespace()).then_some(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dbus_added(id: u32, actions: &[(&str, &str)]) -> NotificationEvent {
        NotificationEvent::Added {
            id,
            replaces_id: 0,
            app_name: "Chat".into(),
            summary: "Anna".into(),
            body: "Hallo".into(),
            urgency: Urgency::Normal,
            actions: actions
                .iter()
                .map(|(k, l)| (k.to_string(), l.to_string()))
                .collect(),
            transient: false,
            timeout_ms: -1,
        }
    }

    #[test]
    fn pairs_dbus_actions_and_bounds_foreign_input() {
        let flat: Vec<String> = ["default", "", "reply", "Reply\nnow", "dangling"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            parse_dbus_actions(&flat),
            vec![
                ("default".to_string(), String::new()),
                ("reply".to_string(), "Reply now".to_string()),
            ]
        );
        let many: Vec<String> = (0..100).map(|i| format!("k{i}")).collect();
        assert_eq!(parse_dbus_actions(&many).len(), MAX_DBUS_ACTIONS);

        assert_eq!(single_line("  a\tb\r\nc  ", 10), "a b  c");
        assert_eq!(single_line("äöüß", 2), "äö…");
        assert_eq!(clip_bytes("äöü", 3), "ä");
        assert_eq!(clip_bytes("abc", 8), "abc");
    }

    #[test]
    fn dbus_actions_are_reported_back_and_never_executed() {
        let mut store = NotificationStore::new();
        assert!(store.apply_event(dbus_added(7, &[("default", ""), ("reply", "Antworten")])));
        let item = &store.items[0];
        assert!(item.is_activatable());
        assert_eq!(item.button_labels(), ["Antworten"]);
        assert!(store.take_signals().is_empty());

        // Clicking the card invokes the sender's default action and closes the notification.
        assert_eq!(store.activate(ToastHit::Default(7)), None);
        assert!(store.items.is_empty());
        assert_eq!(
            store.take_signals(),
            vec![
                NotifySignal::ActionInvoked {
                    id: 7,
                    key: "default".into()
                },
                NotifySignal::Closed {
                    id: 7,
                    reason: CLOSED_DISMISSED
                },
            ]
        );

        // The button invokes the first explicit action.
        store.apply_event(dbus_added(8, &[("default", ""), ("reply", "Antworten")]));
        store.activate(ToastHit::Action(8, 0));
        assert_eq!(
            store.take_signals()[0],
            NotifySignal::ActionInvoked {
                id: 8,
                key: "reply".into()
            }
        );
    }

    #[test]
    fn the_sender_gets_an_activation_token_before_the_action() {
        let mut store = NotificationStore::new();
        store.apply_event(dbus_added(7, &[("default", "")]));
        store.apply_event(dbus_added(8, &[]));
        store.close(8);
        store.activate(ToastHit::Default(7));
        let signals = store.take_signals();
        let without = with_activation_tokens(signals.clone(), || None);
        assert_eq!(without, signals);

        let sent = with_activation_tokens(signals.clone(), || Some("tok".into()));
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[0], signals[0]);
        assert_eq!(
            sent[1],
            NotifySignal::ActivationToken {
                id: 7,
                token: "tok".into()
            }
        );
        assert_eq!(sent[2..], signals[1..]);
    }

    #[test]
    fn closed_signal_carries_the_reason_and_only_goes_to_dbus_senders() {
        let mut store = NotificationStore::new();
        store.apply_event(dbus_added(1, &[]));
        store.apply_event(dbus_added(2, &[]));
        store.apply_event(dbus_added(3, &[]));
        store.push(
            4,
            0,
            "VEXEL".into(),
            "Updates".into(),
            String::new(),
            Urgency::Normal,
            Some(("Open".into(), "vexel-store".into())),
            5000,
        );
        assert!(!store.items[0].from_dbus);

        assert!(store.apply_event(NotificationEvent::Closed { id: 1 }));
        assert!(!store.apply_event(NotificationEvent::Closed { id: 99 }));
        assert!(store.close(2));
        // A trusted local action yields its command, and no D-Bus signal.
        assert_eq!(
            store.activate(ToastHit::Action(4, 0)),
            Some("vexel-store".to_string())
        );
        store.clear_all();
        assert_eq!(
            store.take_signals(),
            vec![
                NotifySignal::Closed {
                    id: 1,
                    reason: CLOSED_BY_CALL
                },
                NotifySignal::Closed {
                    id: 2,
                    reason: CLOSED_DISMISSED
                },
                NotifySignal::Closed {
                    id: 3,
                    reason: CLOSED_DISMISSED
                },
            ]
        );
    }

    #[test]
    fn replacing_keeps_the_id_open_and_eviction_closes_the_oldest() {
        let mut store = NotificationStore::new();
        store.apply_event(dbus_added(1, &[]));
        store.apply_event(NotificationEvent::Added {
            id: 1,
            replaces_id: 1,
            app_name: "Chat".into(),
            summary: "Anna (2)".into(),
            body: String::new(),
            urgency: Urgency::Normal,
            actions: Vec::new(),
            transient: false,
            timeout_ms: -1,
        });
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.items[0].summary, "Anna (2)");
        assert!(store.take_signals().is_empty());

        for id in 2..=(MAX_ITEMS as u32 + 1) {
            store.apply_event(dbus_added(id, &[]));
        }
        assert_eq!(store.items.len(), MAX_ITEMS);
        assert_eq!(
            store.take_signals(),
            vec![NotifySignal::Closed {
                id: 1,
                reason: CLOSED_UNDEFINED
            }]
        );
    }

    #[test]
    fn transient_notifications_do_not_stay_in_the_center() {
        let mut store = NotificationStore::new();
        let mut ev = dbus_added(5, &[]);
        if let NotificationEvent::Added { transient, .. } = &mut ev {
            *transient = true;
        }
        store.apply_event(ev);
        assert_eq!(visible_toasts(&store.items, Instant::now()).count(), 1);
        assert!(store.dismiss_toast(5));
        assert!(store.items.is_empty());

        // Suppressed by do-not-disturb: dropped on the next expiry pass.
        store.dnd = true;
        let mut ev = dbus_added(6, &[]);
        if let NotificationEvent::Added { transient, .. } = &mut ev {
            *transient = true;
        }
        store.apply_event(ev);
        store.apply_event(dbus_added(7, &[]));
        assert!(store.expire_toasts());
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.items[0].id, 7);
    }

    #[test]
    fn critical_notifications_stay_until_dismissed_and_text_is_bounded() {
        let mut store = NotificationStore::new();
        store.apply_event(NotificationEvent::Added {
            id: 1,
            replaces_id: 0,
            app_name: String::new(),
            summary: "Akku\nfast leer".into(),
            body: format!("<b>5 %</b> &amp; fallend {}", "x".repeat(5000)),
            urgency: Urgency::Critical,
            actions: Vec::new(),
            transient: false,
            timeout_ms: -1,
        });
        let item = &store.items[0];
        assert!(item.persistent);
        assert!(!store.has_timed_toasts());
        assert_eq!(item.summary, "Akku fast leer");
        assert!(item.body.starts_with("5 % & fallend"));
        assert_eq!(item.body.chars().count(), MAX_BODY_CHARS + 1);
        // An explicit timeout is still honoured.
        store.apply_event(NotificationEvent::Added {
            id: 2,
            replaces_id: 0,
            app_name: String::new(),
            summary: "x".into(),
            body: String::new(),
            urgency: Urgency::Critical,
            actions: Vec::new(),
            transient: false,
            timeout_ms: 4000,
        });
        assert!(!store.items[0].persistent);
    }

    #[test]
    fn persistent_notifications_outlast_any_time_away() {
        let mut store = NotificationStore::new();
        for (id, urgency, transient) in [(1, Urgency::Critical, false), (2, Urgency::Normal, true)]
        {
            store.apply_event(NotificationEvent::Added {
                id,
                replaces_id: 0,
                app_name: String::new(),
                summary: "x".into(),
                body: String::new(),
                urgency,
                actions: Vec::new(),
                transient,
                timeout_ms: 0,
            });
        }
        // Hours later.
        for item in &mut store.items {
            item.expires_at = Instant::now();
        }
        assert!(!store.expire_toasts());
        assert_eq!(visible_toasts(&store.items, Instant::now()).count(), 2);
        assert_eq!(store.until_next_expiry(), None);
    }

    #[test]
    fn a_stationary_pointer_holds_the_card_now_underneath_it() {
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml")).unwrap();
        let mut text = TextEngine::new();
        let mut store = NotificationStore::new();
        for id in 1..=3 {
            store.apply_event(dbus_added(id, &[]));
        }
        let size = store.desired_toast_surface_size(&mut text, &theme).unwrap();
        let mut canvas = Canvas::new(size.0, size.1).unwrap();
        store.render_toasts(&mut canvas, &mut text, &theme, 1.0);
        let last = &store.hit_zones.last().unwrap().0;
        store.hover_toast_at((10.0, (last.y + last.h / 2) as f64));

        store.apply_event(dbus_added(4, &[]));
        assert_eq!(
            store.desired_toast_surface_size(&mut text, &theme),
            Some(size)
        );
        store.render_toasts(&mut canvas, &mut text, &theme, 1.0);
        for item in &mut store.items {
            item.expires_at = Instant::now();
        }
        assert!(store.expire_toasts());
        assert_eq!(visible_toasts(&store.items, Instant::now()).count(), 1);
        assert_eq!(
            visible_toasts(&store.items, Instant::now())
                .next()
                .unwrap()
                .id,
            2
        );
    }

    #[test]
    fn a_transient_behind_persistent_cards_still_has_a_deadline() {
        let mut store = NotificationStore::new();
        store.apply_event(dbus_added(1, &[]));
        store.items[0].transient = true;
        for id in 2..=4 {
            store.apply_event(dbus_added(id, &[]));
            store.items[0].persistent = true;
        }
        assert!(!store.has_timed_toasts());
        assert!(store.until_next_expiry().is_some());
        store.items[3].expires_at = Instant::now();
        assert_eq!(store.until_next_expiry(), Some(Duration::ZERO));
        assert!(store.expire_toasts());
        assert_eq!(store.until_next_expiry(), None);
        assert_eq!(store.items.len(), 3);
    }

    #[test]
    fn a_toast_is_let_go_when_its_surface_is_replaced_under_the_pointer() {
        let mut store = NotificationStore::new();
        store.apply_event(dbus_added(1, &[]));
        store.hit_zones.push((
            HitRect {
                x: 0,
                y: 0,
                w: 80,
                h: 40,
            },
            ToastHit::Dismiss(1),
        ));
        store.hover_toast_at((10.0, 10.0));
        store.items[0].expires_at = Instant::now();
        // Held up while the pointer is on it.
        assert!(!store.expire_toasts());
        assert_eq!(visible_toasts(&store.items, Instant::now()).count(), 1);

        store.forget_hover();
        store.items[0].expires_at = Instant::now();
        assert!(store.expire_toasts());
        assert!(visible_toasts(&store.items, Instant::now())
            .next()
            .is_none());
    }

    #[test]
    fn line_breaks_of_the_body_are_kept() {
        assert_eq!(multi_line("a\tb\r\n\r\n  c \nd\n", 100), "a b\nc\nd");
        assert_eq!(multi_line("ab\ncd", 4), "ab\nc…");
        let many = "x\n".repeat(500);
        assert_eq!(multi_line(&many, 10_000).lines().count(), MAX_BODY_LINES);
        assert_eq!(strip_basic_markup("<b>one</b>\ntwo"), "one\ntwo");
    }

    #[test]
    fn toasts_grow_with_their_text_and_offer_every_action() {
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("parse catppuccin-mocha theme");
        let mut text = TextEngine::new();
        let mut size_of = |body: &str, actions: &[(&str, &str)]| {
            let mut store = NotificationStore::new();
            let mut event = dbus_added(1, actions);
            if let NotificationEvent::Added { body: b, .. } = &mut event {
                *b = body.into();
            }
            store.apply_event(event);
            let (w, h) = store.desired_toast_surface_size(&mut text, &theme).unwrap();
            for scale in [1.0, 1.25, 2.0, 3.0] {
                let px = |v: u32| (v as f32 * scale).round() as u32;
                let mut canvas = Canvas::new(px(w), px(h)).unwrap();
                store.render_toasts(&mut canvas, &mut text, &theme, scale);
            }
            (h, store)
        };
        let (one, _) = size_of("Hallo", &[]);
        assert_eq!(one, vexel_ui::scale_logical_u32(82));
        let (two, _) = size_of("Hallo\nund noch etwas", &[]);
        let sentence = "Ein Satz einer langen Nachricht. ";
        let (full, store) = size_of(&sentence.repeat(20), &[]);
        assert!(one < two && two < full);
        assert_eq!(store.toast_texts[0].lines, TOAST_BODY_LINES);
        assert!(store.toast_texts[0].body.ends_with('…'));
        assert!(store.toast_texts[0].body.chars().count() > 100);
        // Longer still does not make it any higher.
        assert_eq!(size_of(&sentence.repeat(31), &[]).0, full);

        let actions = [("default", ""), ("yes", "Annehmen"), ("no", "Ablehnen")];
        let (with_buttons, mut store) = size_of("Anruf", &actions);
        assert!(with_buttons > one);
        let zone = |store: &NotificationStore, idx: usize| {
            let zones = store.hit_zones.iter();
            let mut zones = zones.filter(|(_, h)| *h == ToastHit::Action(1, idx));
            zones.next().unwrap().0
        };
        let (yes, no) = (zone(&store, 0), zone(&store, 1));
        assert!(yes.x + yes.w < no.x && yes.y == no.y);
        store.activate(ToastHit::Action(1, 1));
        assert_eq!(
            store.take_signals()[0],
            NotifySignal::ActionInvoked {
                id: 1,
                key: "no".into()
            }
        );
        // Labels far too long still leave every button its place on the card.
        let long = "Sehr lange Beschriftung ohne Ende";
        let (_, store) = size_of("x", &[("a", long), ("b", long), ("c", "OK")]);
        let last = zone(&store, 2);
        assert!(zone(&store, 0).x > 0 && zone(&store, 1).x + zone(&store, 1).w < last.x);
        assert!(last.w >= (68.0 * vexel_ui::ui_layout_scale(3.0)) as i32);
    }

    #[test]
    fn markup_is_stripped_without_eating_comparisons() {
        assert_eq!(strip_basic_markup("<b>Hi</b> <i>there</i>"), "Hi there");
        assert_eq!(
            strip_basic_markup("CPU < 50% &amp;&amp; ok"),
            "CPU < 50% && ok"
        );
        assert_eq!(strip_basic_markup("&amp;lt;tag&amp;gt;"), "&lt;tag&gt;");
        assert_eq!(strip_basic_markup("Let&#39;s g&#xF6; &#X27;"), "Let's gö '");
        assert_eq!(strip_basic_markup("&amp;#39; &#60;b&#62;"), "&#39; <b>");
        // Not an entity, or none that may be shown.
        for text in [
            "a & b; c",
            "&#; &#x; &#+39;",
            "&#0;",
            "&#27;[0m",
            "&#xD800;",
            "&",
        ] {
            assert_eq!(strip_basic_markup(text), text);
        }
    }
}
