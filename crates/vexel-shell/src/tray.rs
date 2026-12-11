use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tracing::{info, warn};
use zbus::blocking::{Connection, Proxy};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayIconPixmap {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA8888 pixel data
    pub rgba: Vec<u8>,
}

impl TrayIconPixmap {
    /// Trims transparent outer padding so apps that include internal margins (e.g. 18x18 inside 24x24)
    /// and apps that draw edge-to-edge (e.g. Flameshot, Telegram) share a uniform visual scale.
    pub fn normalize_bounds(&self) -> Self {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.rgba.len() < w * h * 4 {
            return self.clone();
        }
        const ALPHA_THRESHOLD: u8 = 8;
        let mut min_x = w;
        let mut min_y = h;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;

        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                if self.rgba[(row + x) * 4 + 3] > ALPHA_THRESHOLD {
                    found = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        if !found {
            return self.clone();
        }
        let nw = max_x - min_x + 1;
        let nh = max_y - min_y + 1;
        if nw == w && nh == h {
            return self.clone();
        }
        let mut out = Vec::with_capacity(nw * nh * 4);
        for y in min_y..=max_y {
            let start = (y * w + min_x) * 4;
            let end = start + nw * 4;
            out.extend_from_slice(&self.rgba[start..end]);
        }
        Self {
            width: nw as u32,
            height: nh as u32,
            rgba: out,
        }
    }

    /// Mean alpha coverage in `[0.0, 1.0]` used for subtle optical weight compensation
    /// on heavy full-bleed icons vs. lighter symbolic/outlined glyphs.
    pub fn opaque_fill_ratio(&self) -> f32 {
        let pixels = (self.width as usize) * (self.height as usize);
        if pixels == 0 || self.rgba.len() < pixels * 4 {
            return 0.0;
        }
        let sum: u64 = self.rgba[..pixels * 4]
            .chunks_exact(4)
            .map(|px| px[3] as u64)
            .sum();
        (sum as f64 / (pixels as f64 * 255.0)) as f32
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    /// Unique identifier (`bus_name/object_path`)
    pub key: String,
    pub service: String,
    pub object_path: String,
    pub id: String,
    pub title: String,
    pub icon_name: String,
    pub needs_attention: bool,
    pub pixmap: Option<TrayIconPixmap>,
}

impl TrayItem {
    pub fn short_label(&self) -> String {
        let src = if !self.title.is_empty() {
            self.title.as_str()
        } else if !self.id.is_empty() {
            self.id.as_str()
        } else {
            self.icon_name.as_str()
        };
        let chars: String = src
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(2)
            .collect();
        if chars.is_empty() {
            "SN".to_string()
        } else {
            chars.to_ascii_uppercase()
        }
    }
}

#[derive(Debug)]
pub enum TrayCommand {
    Activate {
        service: String,
        object_path: String,
        x: i32,
        y: i32,
    },
    SecondaryActivate {
        service: String,
        object_path: String,
        x: i32,
        y: i32,
    },
    Refresh,
}

struct WatcherService {
    items: Arc<Mutex<Vec<String>>>,
    trigger_tx: Sender<TrayCommand>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl WatcherService {
    fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
    ) {
        let key = normalize_sni_service(service, hdr.sender().map(|s| s.as_str()));
        if let Ok(mut list) = self.items.lock() {
            if !list.contains(&key) {
                list.push(key);
            }
        }
        let _ = self.trigger_tx.send(TrayCommand::Refresh);
    }

    fn register_status_notifier_host(&self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().map(|l| l.clone()).unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

pub fn normalize_sni_service(service: &str, sender: Option<&str>) -> String {
    if service.starts_with('/') {
        let bus = sender.unwrap_or("org.kde.StatusNotifierItem");
        format!("{bus}{service}")
    } else if service.contains('/') {
        service.to_string()
    } else {
        format!("{service}/StatusNotifierItem")
    }
}

pub fn split_sni_key(key: &str) -> (&str, &str) {
    match key.find('/') {
        Some(idx) => (&key[..idx], &key[idx..]),
        None => (key, "/StatusNotifierItem"),
    }
}

/// Converts Freedesktop SNI `IconPixmap` (big-endian ARGB32 network byte order) into straight RGBA8888.
pub fn sni_argb32_to_rgba(width: i32, height: i32, argb: &[u8]) -> Option<TrayIconPixmap> {
    if width <= 0 || height <= 0 || width > 256 || height > 256 {
        return None;
    }
    let expected = (width as usize) * (height as usize) * 4;
    if argb.len() < expected {
        return None;
    }
    let mut rgba = Vec::with_capacity(expected);
    for px in argb[..expected].chunks_exact(4) {
        let a = px[0];
        let r = px[1];
        let g = px[2];
        let b = px[3];
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    Some(TrayIconPixmap {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

fn fetch_sni_item(conn: &Connection, key: &str) -> Option<TrayItem> {
    let (service, path) = split_sni_key(key);
    let proxy = Proxy::new(conn, service, path, "org.kde.StatusNotifierItem").ok()?;

    let status: String = proxy.get_property("Status").unwrap_or_else(|_| "Active".into());
    if status.eq_ignore_ascii_case("Passive") {
        return None;
    }
    let id: String = proxy.get_property("Id").unwrap_or_default();
    let title: String = proxy.get_property("Title").unwrap_or_default();
    let icon_name: String = proxy.get_property("IconName").unwrap_or_default();

    // Pick best-sized pixmap (preferring >= 24px, largest available) and trim transparent margins
    let pixmap = proxy
        .get_property::<Vec<(i32, i32, Vec<u8>)>>("IconPixmap")
        .ok()
        .and_then(|mut list| {
            list.sort_by_key(|(w, h, _)| (*w).min(*h));
            list.into_iter()
                .rev()
                .find_map(|(w, h, data)| sni_argb32_to_rgba(w, h, &data))
                .map(|pix| pix.normalize_bounds())
        });

    Some(TrayItem {
        key: key.to_string(),
        service: service.to_string(),
        object_path: path.to_string(),
        id,
        title,
        icon_name,
        needs_attention: status.eq_ignore_ascii_case("NeedsAttention"),
        pixmap,
    })
}

fn query_host_watcher_items(conn: &Connection) -> Vec<String> {
    let Ok(proxy) = Proxy::new(
        conn,
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
    ) else {
        return Vec::new();
    };
    proxy
        .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
        .unwrap_or_default()
}

pub struct TrayWorker {
    cmd_tx: Sender<TrayCommand>,
    items_rx: Receiver<Vec<TrayItem>>,
}

impl TrayWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<TrayCommand>();
        let (items_tx, items_rx) = mpsc::channel::<Vec<TrayItem>>();
        let trigger_tx = cmd_tx.clone();

        let _ = thread::Builder::new()
            .name("vexel-sni-tray".into())
            .spawn(move || {
                let owned_keys = Arc::new(Mutex::new(Vec::<String>::new()));
                let svc = WatcherService {
                    items: owned_keys.clone(),
                    trigger_tx,
                };

                // Try owning org.kde.StatusNotifierWatcher (real DRM/KMS & NixOS VM);
                // if nested under a host DE that already owns it, fall back to mirroring host SNI items!
                let (conn, owns_watcher) = match zbus::blocking::connection::Builder::session()
                    .and_then(|b| b.name("org.kde.StatusNotifierWatcher"))
                    .and_then(|b| b.serve_at("/StatusNotifierWatcher", svc))
                    .and_then(|b| b.build())
                {
                    Ok(c) => {
                        info!("registered D-Bus org.kde.StatusNotifierWatcher (SNI System Tray)");
                        (c, true)
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "org.kde.StatusNotifierWatcher already owned (nested mode) — mirroring host SNI tray items"
                        );
                        match Connection::session() {
                            Ok(c) => (c, false),
                            Err(_) => return,
                        }
                    }
                };

                let mut last_sent: Vec<TrayItem> = Vec::new();
                let mut dead_counts: HashMap<String, u8> = HashMap::new();

                loop {
                    let keys: Vec<String> = if owns_watcher {
                        owned_keys.lock().map(|l| l.clone()).unwrap_or_default()
                    } else {
                        query_host_watcher_items(&conn)
                    };

                    let mut resolved = Vec::new();
                    let mut dead_keys = Vec::new();
                    for key in &keys {
                        if let Some(item) = fetch_sni_item(&conn, key) {
                            dead_counts.remove(key);
                            resolved.push(item);
                        } else {
                            let c = dead_counts.entry(key.clone()).or_insert(0);
                            *c = c.saturating_add(1);
                            if owns_watcher && *c >= 3 {
                                dead_keys.push(key.clone());
                            }
                        }
                    }

                    if owns_watcher && !dead_keys.is_empty() {
                        if let Ok(mut list) = owned_keys.lock() {
                            list.retain(|k| !dead_keys.contains(k));
                        }
                    }

                    if resolved != last_sent {
                        last_sent = resolved.clone();
                        if items_tx.send(resolved).is_err() {
                            break;
                        }
                    }

                    match cmd_rx.recv_timeout(Duration::from_secs(3)) {
                        Ok(TrayCommand::Refresh) => {}
                        Ok(TrayCommand::Activate {
                            service,
                            object_path,
                            x,
                            y,
                        }) => {
                            if let Ok(proxy) =
                                Proxy::new(&conn, service.as_str(), object_path.as_str(), "org.kde.StatusNotifierItem")
                            {
                                let _: Result<(), _> = proxy.call("Activate", &(x, y));
                            }
                        }
                        Ok(TrayCommand::SecondaryActivate {
                            service,
                            object_path,
                            x,
                            y,
                        }) => {
                            if let Ok(proxy) =
                                Proxy::new(&conn, service.as_str(), object_path.as_str(), "org.kde.StatusNotifierItem")
                            {
                                if proxy.call::<_, _, ()>("ContextMenu", &(x, y)).is_err() {
                                    let _: Result<(), _> = proxy.call("SecondaryActivate", &(x, y));
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });

        Self { cmd_tx, items_rx }
    }

    pub fn poll_latest(&self) -> Option<Vec<TrayItem>> {
        let mut latest = None;
        while let Ok(items) = self.items_rx.try_recv() {
            latest = Some(items);
        }
        latest
    }

    pub fn activate(&self, item: &TrayItem, x: i32, y: i32) {
        let _ = self.cmd_tx.send(TrayCommand::Activate {
            service: item.service.clone(),
            object_path: item.object_path.clone(),
            x,
            y,
        });
    }

    pub fn secondary_activate(&self, item: &TrayItem, x: i32, y: i32) {
        let _ = self.cmd_tx.send(TrayCommand::SecondaryActivate {
            service: item.service.clone(),
            object_path: item.object_path.clone(),
            x,
            y,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_sni_service_keys() {
        assert_eq!(
            normalize_sni_service("/StatusNotifierItem", Some(":1.42")),
            ":1.42/StatusNotifierItem"
        );
        assert_eq!(
            normalize_sni_service("org.kde.StatusNotifierItem-123-1", None),
            "org.kde.StatusNotifierItem-123-1/StatusNotifierItem"
        );
        assert_eq!(split_sni_key(":1.42/org/ayatana/item"), (":1.42", "/org/ayatana/item"));
    }

    #[test]
    fn converts_argb32_pixmap_to_rgba() {
        let argb = [255u8, 10, 20, 30, 128, 40, 50, 60];
        let pix = sni_argb32_to_rgba(2, 1, &argb).expect("valid pixmap");
        assert_eq!(pix.rgba, vec![10, 20, 30, 255, 40, 50, 60, 128]);
    }

    #[test]
    fn trims_transparent_margins_and_computes_fill_ratio() {
        // 4x4 pixmap with a 2x2 opaque block in the center
        let mut rgba = vec![0u8; 4 * 4 * 4];
        for y in 1..=2 {
            for x in 1..=2 {
                let off = (y * 4 + x) * 4;
                rgba[off] = 200;
                rgba[off + 1] = 100;
                rgba[off + 2] = 50;
                rgba[off + 3] = 255;
            }
        }
        let pix = TrayIconPixmap {
            width: 4,
            height: 4,
            rgba,
        };
        let trimmed = pix.normalize_bounds();
        assert_eq!((trimmed.width, trimmed.height), (2, 2));
        assert!((trimmed.opaque_fill_ratio() - 1.0).abs() < 1e-4);
    }
}
