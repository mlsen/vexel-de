use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tracing::{info, warn};
use vexel_ui::{Color, IconLoader, IconPixmap};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure, Value};

use crate::notifications::claim_bus_name;

pub type TrayIconPixmap = IconPixmap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    /// Unique identifier (`bus_name/object_path`)
    pub key: String,
    pub service: String,
    pub object_path: String,
    pub id: String,
    pub title: String,
    pub icon_name: String,
    pub icon_theme_path: String,
    pub menu_path: Option<String>,
    pub item_is_menu: bool,
    pub needs_attention: bool,
    pub pixmap: Option<TrayIconPixmap>,
    pub fill_ratio_milli: u16,
}

impl TrayItem {
    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            self.title.clone()
        } else if !self.id.is_empty() {
            self.id.clone()
        } else {
            self.icon_name.clone()
        }
    }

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Separator,
    Item {
        id: i32,
        label: String,
        enabled: bool,
        checked: bool,
        /// Opens further entries instead of doing something itself.
        submenu: bool,
    },
}

#[derive(Debug, Clone)]
pub struct TrayMenuResponse {
    pub service: String,
    pub menu_path: String,
    pub anchor_x: i32,
    /// Number and name of the submenus on the way here; empty for the menu itself.
    pub path: Vec<(i32, String)>,
    /// Asked for from within the open menu, which it takes the place of.
    pub in_place: bool,
    pub entries: Vec<TrayMenuEntry>,
}

#[derive(Debug)]
pub enum TrayCommand {
    Activate {
        service: String,
        object_path: String,
        menu_path: Option<String>,
        x: i32,
        y: i32,
    },
    Click {
        service: String,
        object_path: String,
        methods: ClickMethods,
        x: i32,
        y: i32,
    },
    Scroll {
        service: String,
        object_path: String,
        delta: i32,
        orientation: &'static str,
    },
    FetchMenu {
        service: String,
        object_path: String,
        menu_path: String,
        anchor_x: i32,
        x: i32,
        y: i32,
    },
    FetchSubmenu {
        service: String,
        menu_path: String,
        anchor_x: i32,
        path: Vec<(i32, String)>,
    },
    TriggerMenuItem {
        service: String,
        menu_path: String,
        item_id: i32,
    },
    SetAppearance {
        prefer_dark: bool,
        text_color: Color,
        icon_theme: Option<String>,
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

/// Strips single GTK/Qt mnemonic underscores (`_Take Screenshot` -> `Take Screenshot`, `a__b` -> `a_b`).
pub fn strip_mnemonic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                out.push('_');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Converts Freedesktop SNI `IconPixmap` (big-endian ARGB32 network byte order) into straight RGBA8888.
pub fn sni_argb32_to_rgba(width: i32, height: i32, argb: &[u8]) -> Option<TrayIconPixmap> {
    if width <= 0 || height <= 0 || width > 512 || height > 512 {
        return None;
    }
    let expected = (width as usize) * (height as usize) * 4;
    if argb.len() < expected {
        return None;
    }
    let mut rgba = Vec::with_capacity(expected);
    for px in argb[..expected].as_chunks::<4>().0 {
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

enum SniFetch {
    Active(Box<TrayItem>),
    Passive,
    Dead,
}

/// All StatusNotifierItem properties the tray needs, fetched with a single `GetAll`
/// round trip (pixmaps are deserialized straight into byte vectors).
#[derive(Debug, Default, zbus::zvariant::DeserializeDict, zbus::zvariant::Type)]
#[zvariant(
    signature = "a{sv}",
    rename_all = "PascalCase",
    crate = "zbus::zvariant"
)]
struct SniProps {
    status: Option<String>,
    id: Option<String>,
    title: Option<String>,
    icon_name: Option<String>,
    icon_theme_path: Option<String>,
    menu: Option<OwnedObjectPath>,
    item_is_menu: Option<bool>,
    icon_pixmap: Option<Vec<(i32, i32, Vec<u8>)>>,
}

fn fetch_sni_props(conn: &Connection, service: &str, path: &str) -> Option<SniProps> {
    let reply = conn
        .call_method(
            Some(service),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &("org.kde.StatusNotifierItem",),
        )
        .ok()?;
    reply.body().deserialize::<SniProps>().ok()
}

fn fetch_sni_item(
    conn: &Connection,
    key: &str,
    icons: &mut IconLoader,
    prefer_dark: bool,
    text_color: Color,
) -> SniFetch {
    let (service, path) = split_sni_key(key);
    if let Some(props) = fetch_sni_props(conn, service, path) {
        return build_sni_item(key, service, path, props, icons, prefer_dark, text_color);
    }
    // Fallback for items whose GetAll fails or carries unexpected types: per-property reads
    // without the proxy's AddMatch/GetAll property-cache setup.
    let Ok(proxy) = zbus::blocking::proxy::Builder::<Proxy<'_>>::new(conn)
        .destination(service)
        .and_then(|b| b.path(path))
        .and_then(|b| b.interface("org.kde.StatusNotifierItem"))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
    else {
        return SniFetch::Dead;
    };

    let status: String = match proxy.get_property("Status") {
        Ok(s) => s,
        Err(_) => {
            // Check whether the peer is alive at all before assuming active
            if proxy.get_property::<String>("Id").is_err()
                && proxy.get_property::<String>("IconName").is_err()
            {
                return SniFetch::Dead;
            }
            "Active".into()
        }
    };
    if status.eq_ignore_ascii_case("Passive") {
        return SniFetch::Passive;
    }
    let props = SniProps {
        status: Some(status),
        id: proxy.get_property("Id").ok(),
        title: proxy.get_property("Title").ok(),
        icon_name: proxy.get_property("IconName").ok(),
        icon_theme_path: proxy.get_property("IconThemePath").ok(),
        menu: proxy.get_property("Menu").ok(),
        item_is_menu: proxy.get_property("ItemIsMenu").ok(),
        icon_pixmap: proxy.get_property("IconPixmap").ok(),
    };
    build_sni_item(key, service, path, props, icons, prefer_dark, text_color)
}

#[allow(clippy::too_many_arguments)]
fn build_sni_item(
    key: &str,
    service: &str,
    path: &str,
    props: SniProps,
    icons: &mut IconLoader,
    prefer_dark: bool,
    text_color: Color,
) -> SniFetch {
    let status = props.status.unwrap_or_else(|| "Active".into());
    if status.eq_ignore_ascii_case("Passive") {
        return SniFetch::Passive;
    }
    let id = props.id.unwrap_or_default();
    let title = props.title.unwrap_or_default();
    let icon_name = props.icon_name.unwrap_or_default();
    let icon_theme_path = props.icon_theme_path.unwrap_or_default();
    let menu_path: Option<String> = props
        .menu
        .map(|p| p.as_str().to_string())
        .filter(|p| !p.is_empty() && p != "/NO_DBUSMENU");
    let item_is_menu = props.item_is_menu.unwrap_or(false);

    // 1. Prefer SNI IconPixmap (largest available), trimmed to visible bounds
    let mut pixmap = props.icon_pixmap.and_then(|mut list| {
        list.sort_by_key(|(w, h, _)| (*w).min(*h));
        list.into_iter()
            .rev()
            .find_map(|(w, h, data)| sni_argb32_to_rgba(w, h, &data))
            .map(|pix| pix.normalize_bounds())
    });

    // 2. Fallback: resolve PNG/SVG from IconThemePath & system XDG icon themes
    if pixmap.is_none() {
        let extra = if icon_theme_path.is_empty() {
            None
        } else {
            Some(icon_theme_path.as_str())
        };
        if !icon_name.is_empty() {
            pixmap = icons.load(&icon_name, extra, prefer_dark, true, 48, text_color);
        }
        if pixmap.is_none() && !id.is_empty() && id != icon_name {
            pixmap = icons.load(&id, extra, prefer_dark, true, 48, text_color);
        }
    }

    let fill_ratio_milli = pixmap
        .as_ref()
        .map(|p| (p.opaque_fill_ratio() * 1000.0).round().clamp(0.0, 1000.0) as u16)
        .unwrap_or(0);

    SniFetch::Active(Box::new(TrayItem {
        key: key.to_string(),
        service: service.to_string(),
        object_path: path.to_string(),
        id,
        title,
        icon_name,
        icon_theme_path,
        menu_path,
        item_is_menu,
        needs_attention: status.eq_ignore_ascii_case("NeedsAttention"),
        pixmap,
        fill_ratio_milli,
    }))
}

/// Reads the menu, or the submenu `parent` of it (0 is the menu itself).
fn fetch_dbusmenu_entries(
    conn: &Connection,
    service: &str,
    menu_path: &str,
    parent: i32,
) -> Vec<TrayMenuEntry> {
    let Ok(proxy) = Proxy::new(conn, service, menu_path, "com.canonical.dbusmenu") else {
        return Vec::new();
    };
    // Notify app before reading layout (some Qt/GTK apps populate lazily in AboutToShow)
    let _: Result<bool, _> = proxy.call("AboutToShow", &(parent,));

    let prop_names: Vec<&str> = Vec::new();
    let Ok((_rev, root)) = proxy
        .call::<_, _, (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>))>(
            "GetLayout",
            &(parent, 2i32, prop_names),
        )
    else {
        return Vec::new();
    };
    parse_menu_items(root.2)
}

fn parse_menu_items(children: Vec<OwnedValue>) -> Vec<TrayMenuEntry> {
    let mut entries = Vec::new();
    for child_val in children {
        let Ok(st) = Structure::try_from(child_val) else {
            continue;
        };
        let fields = st.fields();
        if fields.len() < 2 {
            continue;
        }
        let Ok(id) = i32::try_from(&fields[0]) else {
            continue;
        };
        let Ok(props) = HashMap::<String, Value<'_>>::try_from(fields[1].clone()) else {
            continue;
        };

        // Skip invisible items
        if let Some(v) = props.get("visible") {
            if bool::try_from(v).ok() == Some(false) {
                continue;
            }
        }
        // Separators
        if let Some(v) = props.get("type") {
            if let Ok(t) = <&str>::try_from(v) {
                if t == "separator" {
                    entries.push(TrayMenuEntry::Separator);
                    continue;
                }
            }
        }

        let label = props
            .get("label")
            .and_then(|v| <&str>::try_from(v).ok())
            .map(strip_mnemonic)
            .unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let enabled = props
            .get("enabled")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(true);
        let checked = props
            .get("toggle-state")
            .and_then(|v| i32::try_from(v).ok())
            .map(|n| n == 1)
            .unwrap_or(false);
        let has_children = matches!(fields.get(2), Some(Value::Array(a)) if !a.is_empty());
        let submenu = has_children
            || props
                .get("children-display")
                .and_then(|v| <&str>::try_from(v).ok())
                == Some("submenu");

        entries.push(TrayMenuEntry::Item {
            id,
            label,
            enabled,
            checked,
            submenu,
        });
    }
    entries
}

/// Whether the program answered that it has no `Activate` (libappindicator offers a menu
/// only). A program that is merely slow must not get its menu opened on top.
fn activate_not_offered(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::MethodError(name, _, _) => {
            name.as_str() != "org.freedesktop.DBus.Error.NoReply"
        }
        zbus::Error::FDO(err) => matches!(
            **err,
            zbus::fdo::Error::UnknownMethod(_)
                | zbus::fdo::Error::UnknownInterface(_)
                | zbus::fdo::Error::NotSupported(_)
        ),
        _ => false,
    }
}

/// What a click asks the program for, best choice first.
type ClickMethods = [&'static str; 2];
const MIDDLE_CLICK: ClickMethods = ["SecondaryActivate", "ContextMenu"];
/// For icons without a menu of their own that the shell could show.
const RIGHT_CLICK: ClickMethods = ["ContextMenu", "SecondaryActivate"];

/// Calls the second method only if the program does not have the first one.
fn call_first_offered(methods: ClickMethods, mut call: impl FnMut(&str) -> zbus::Result<()>) {
    for method in methods {
        match call(method) {
            Err(err) if activate_not_offered(&err) => {}
            _ => return,
        }
    }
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

const SNI_SIGNAL_RULE: &str = "type='signal',interface='org.kde.StatusNotifierItem'";
const SNI_HOST_WATCHER_RULE: &str = "type='signal',interface='org.kde.StatusNotifierWatcher'";
const NAME_OWNER_RULE: &str = "type='signal',sender='org.freedesktop.DBus',\
    interface='org.freedesktop.DBus',member='NameOwnerChanged'";

/// Turns tray-relevant D-Bus signals into `TrayCommand::Refresh` and drops items whose
/// owner left the bus right away (instead of polling every item every few seconds).
fn spawn_sni_signal_watcher(
    conn: Connection,
    owned_keys: Arc<Mutex<Vec<String>>>,
    owns_watcher: bool,
    tx: Sender<TrayCommand>,
) {
    let _ = thread::Builder::new()
        .name("vexel-sni-signals".into())
        .spawn(move || {
            let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&conn) else {
                return;
            };
            let iter = zbus::blocking::MessageIterator::from(&conn);
            let mut rules = vec![SNI_SIGNAL_RULE, NAME_OWNER_RULE];
            if !owns_watcher {
                rules.push(SNI_HOST_WATCHER_RULE);
            }
            for rule in rules {
                if let Ok(r) = zbus::MatchRule::try_from(rule) {
                    if let Err(err) = dbus.add_match_rule(r) {
                        warn!(rule, error = %err, "tray: D-Bus AddMatch failed");
                    }
                }
            }
            for msg in iter {
                let Ok(msg) = msg else {
                    continue;
                };
                let header = msg.header();
                if header.message_type() != zbus::message::Type::Signal {
                    continue;
                }
                let iface = header.interface().map(|i| i.as_str().to_owned());
                let member = header.member().map(|m| m.as_str().to_owned());
                let refresh = match (iface.as_deref(), member.as_deref()) {
                    (Some("org.kde.StatusNotifierItem"), _) => true,
                    (Some("org.kde.StatusNotifierWatcher"), _) => !owns_watcher,
                    (Some("org.freedesktop.DBus"), Some("NameOwnerChanged")) => {
                        let Ok((name, _old, new)) =
                            msg.body().deserialize::<(String, String, String)>()
                        else {
                            continue;
                        };
                        if !new.is_empty() {
                            false
                        } else if owns_watcher {
                            let mut removed = false;
                            if let Ok(mut list) = owned_keys.lock() {
                                let before = list.len();
                                list.retain(|k| split_sni_key(k).0 != name);
                                removed = list.len() != before;
                            }
                            removed
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if refresh && tx.send(TrayCommand::Refresh).is_err() {
                    break;
                }
            }
        });
}

pub struct TrayWorker {
    cmd_tx: Sender<TrayCommand>,
    items_rx: Receiver<Vec<TrayItem>>,
    menu_rx: Receiver<TrayMenuResponse>,
}

impl TrayWorker {
    pub fn spawn(
        initial_dark: bool,
        initial_text_color: Color,
        initial_icon_theme: Option<String>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<TrayCommand>();
        let (items_tx, items_rx) = mpsc::channel::<Vec<TrayItem>>();
        let (menu_tx, menu_rx) = mpsc::channel::<TrayMenuResponse>();
        let trigger_tx = cmd_tx.clone();
        let signal_tx = cmd_tx.clone();

        let _ = thread::Builder::new()
            .name("vexel-sni-tray".into())
            .spawn(move || {
                let owned_keys = Arc::new(Mutex::new(Vec::<String>::new()));
                let svc = WatcherService {
                    items: owned_keys.clone(),
                    trigger_tx,
                };

                // Use a short bounded method timeout (800ms) so one hung Steam/Electron tray app
                // NEVER freezes all SNI tray icons & context menus for 25–200 seconds!
                let (conn, owns_watcher) = match zbus::blocking::connection::Builder::session()
                    .map(|b| b.method_timeout(Duration::from_millis(800)))
                    .and_then(|b| b.serve_at("/StatusNotifierWatcher", svc))
                    .and_then(|b| b.build())
                    .and_then(|c| {
                        claim_bus_name(&c, "org.kde.StatusNotifierWatcher").map(|()| c)
                    })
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
                        match zbus::blocking::connection::Builder::session()
                            .map(|b| b.method_timeout(Duration::from_millis(800)))
                            .and_then(|b| b.build())
                        {
                            Ok(c) => (c, false),
                            Err(_) => return,
                        }
                    }
                };

                spawn_sni_signal_watcher(conn.clone(), owned_keys.clone(), owns_watcher, signal_tx);

                let mut icons = IconLoader::new();
                icons.set_preferred_theme(initial_icon_theme);
                let mut pending: VecDeque<TrayCommand> = VecDeque::new();
                let mut prefer_dark = initial_dark;
                let mut text_color = initial_text_color;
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
                        match fetch_sni_item(&conn, key, &mut icons, prefer_dark, text_color) {
                            SniFetch::Active(item) => {
                                dead_counts.remove(key);
                                resolved.push(*item);
                            }
                            SniFetch::Passive => {
                                // Keep Passive items registered so they reappear immediately when Active again!
                                dead_counts.remove(key);
                            }
                            SniFetch::Dead => {
                                let c = dead_counts.entry(key.clone()).or_insert(0);
                                *c = c.saturating_add(1);
                                if owns_watcher && *c >= 3 {
                                    dead_keys.push(key.clone());
                                }
                            }
                        }
                    }

                    if owns_watcher && !dead_keys.is_empty() {
                        if let Ok(mut list) = owned_keys.lock() {
                            list.retain(|k| !dead_keys.contains(k));
                        }
                        for dk in &dead_keys {
                            dead_counts.remove(dk);
                        }
                    }

                    if resolved != last_sent {
                        last_sent = resolved.clone();
                        if items_tx.send(resolved).is_err() {
                            break;
                        }
                        crate::wake::notify();
                    }

                    // Item changes arrive as SNI signals / NameOwnerChanged (see
                    // `spawn_sni_signal_watcher`); the timeout is only a slow safety net.
                    let next = match pending.pop_front() {
                        Some(c) => Ok(c),
                        None => cmd_rx.recv_timeout(Duration::from_secs(60)),
                    };
                    if matches!(next, Ok(TrayCommand::Refresh)) {
                        // Coalesce icon-animation / registration bursts into one refetch.
                        thread::sleep(Duration::from_millis(150));
                        while let Ok(c) = cmd_rx.try_recv() {
                            if !matches!(c, TrayCommand::Refresh) {
                                pending.push_back(c);
                            }
                        }
                    }

                    match next {
                        Ok(TrayCommand::Refresh) => {}
                        Ok(TrayCommand::SetAppearance {
                            prefer_dark: next_dark,
                            text_color: next_col,
                            icon_theme: next_icon_theme,
                        }) => {
                            icons.set_preferred_theme(next_icon_theme);
                            if prefer_dark != next_dark || text_color != next_col {
                                prefer_dark = next_dark;
                                text_color = next_col;
                                icons.clear_cache();
                            }
                        }
                        Ok(TrayCommand::Activate {
                            service,
                            object_path,
                            menu_path,
                            x,
                            y,
                        }) => {
                            if let Ok(proxy) = Proxy::new(
                                &conn,
                                service.as_str(),
                                object_path.as_str(),
                                "org.kde.StatusNotifierItem",
                            ) {
                                let activated: Result<(), _> = proxy.call("Activate", &(x, y));
                                match (activated, menu_path) {
                                    (Err(err), Some(menu_path)) if activate_not_offered(&err) => {
                                        pending.push_front(TrayCommand::FetchMenu {
                                            service: service.clone(),
                                            object_path: object_path.clone(),
                                            menu_path,
                                            anchor_x: x,
                                            x,
                                            y,
                                        });
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(TrayCommand::Click {
                            service,
                            object_path,
                            methods,
                            x,
                            y,
                        }) => {
                            if let Ok(proxy) = Proxy::new(
                                &conn,
                                service.as_str(),
                                object_path.as_str(),
                                "org.kde.StatusNotifierItem",
                            ) {
                                call_first_offered(methods, |name| proxy.call(name, &(x, y)));
                            }
                        }
                        Ok(TrayCommand::Scroll {
                            service,
                            object_path,
                            delta,
                            orientation,
                        }) => {
                            if let Ok(proxy) = Proxy::new(
                                &conn,
                                service.as_str(),
                                object_path.as_str(),
                                "org.kde.StatusNotifierItem",
                            ) {
                                let _: Result<(), _> = proxy.call("Scroll", &(delta, orientation));
                            }
                        }
                        Ok(TrayCommand::FetchMenu {
                            service,
                            object_path,
                            menu_path,
                            anchor_x,
                            x,
                            y,
                        }) => {
                            let entries = fetch_dbusmenu_entries(&conn, &service, &menu_path, 0);
                            if !entries.is_empty() {
                                let _ = menu_tx.send(TrayMenuResponse {
                                    service,
                                    menu_path,
                                    anchor_x,
                                    path: Vec::new(),
                                    in_place: false,
                                    entries,
                                });
                                crate::wake::notify();
                            } else if let Ok(proxy) = Proxy::new(
                                &conn,
                                service.as_str(),
                                object_path.as_str(),
                                "org.kde.StatusNotifierItem",
                            ) {
                                call_first_offered(RIGHT_CLICK, |name| proxy.call(name, &(x, y)));
                            }
                        }
                        Ok(TrayCommand::FetchSubmenu {
                            service,
                            menu_path,
                            anchor_x,
                            path,
                        }) => {
                            let parent = path.last().map(|(id, _)| *id).unwrap_or(0);
                            let entries =
                                fetch_dbusmenu_entries(&conn, &service, &menu_path, parent);
                            let _ = menu_tx.send(TrayMenuResponse {
                                service,
                                menu_path,
                                anchor_x,
                                path,
                                in_place: true,
                                entries,
                            });
                            crate::wake::notify();
                        }
                        Ok(TrayCommand::TriggerMenuItem {
                            service,
                            menu_path,
                            item_id,
                        }) => {
                            if let Ok(proxy) = Proxy::new(
                                &conn,
                                service.as_str(),
                                menu_path.as_str(),
                                "com.canonical.dbusmenu",
                            ) {
                                let _: Result<(), _> = proxy.call(
                                    "Event",
                                    &(item_id, "clicked", Value::from(0i32), 0u32),
                                );
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });

        Self {
            cmd_tx,
            items_rx,
            menu_rx,
        }
    }

    pub fn poll_latest(&self) -> Option<Vec<TrayItem>> {
        let mut latest = None;
        while let Ok(items) = self.items_rx.try_recv() {
            latest = Some(items);
        }
        latest
    }

    pub fn poll_menu(&self) -> Option<TrayMenuResponse> {
        let mut latest = None;
        while let Ok(menu) = self.menu_rx.try_recv() {
            latest = Some(menu);
        }
        latest
    }

    pub fn set_appearance(&self, prefer_dark: bool, text_color: Color, icon_theme: Option<String>) {
        let _ = self.cmd_tx.send(TrayCommand::SetAppearance {
            prefer_dark,
            text_color,
            icon_theme,
        });
    }

    pub fn activate(&self, item: &TrayItem, x: i32, y: i32) {
        if item.item_is_menu {
            if let Some(ref menu_path) = item.menu_path {
                let _ = self.cmd_tx.send(TrayCommand::FetchMenu {
                    service: item.service.clone(),
                    object_path: item.object_path.clone(),
                    menu_path: menu_path.clone(),
                    anchor_x: x,
                    x,
                    y,
                });
                return;
            }
        }
        let _ = self.cmd_tx.send(TrayCommand::Activate {
            service: item.service.clone(),
            object_path: item.object_path.clone(),
            menu_path: item.menu_path.clone(),
            x,
            y,
        });
    }

    pub fn secondary_activate(&self, item: &TrayItem, x: i32, y: i32) {
        let _ = self.cmd_tx.send(TrayCommand::Click {
            service: item.service.clone(),
            object_path: item.object_path.clone(),
            methods: MIDDLE_CLICK,
            x,
            y,
        });
    }

    pub fn scroll(&self, item: &TrayItem, delta: i32) {
        let _ = self.cmd_tx.send(TrayCommand::Scroll {
            service: item.service.clone(),
            object_path: item.object_path.clone(),
            delta,
            orientation: "vertical",
        });
    }

    pub fn open_context_menu(&self, item: &TrayItem, anchor_x: i32, x: i32, y: i32) {
        if let Some(ref menu_path) = item.menu_path {
            let _ = self.cmd_tx.send(TrayCommand::FetchMenu {
                service: item.service.clone(),
                object_path: item.object_path.clone(),
                menu_path: menu_path.clone(),
                anchor_x,
                x,
                y,
            });
        } else {
            let _ = self.cmd_tx.send(TrayCommand::Click {
                service: item.service.clone(),
                object_path: item.object_path.clone(),
                methods: RIGHT_CLICK,
                x,
                y,
            });
        }
    }

    pub fn open_submenu(
        &self,
        service: String,
        menu_path: String,
        anchor_x: i32,
        path: Vec<(i32, String)>,
    ) {
        let _ = self.cmd_tx.send(TrayCommand::FetchSubmenu {
            service,
            menu_path,
            anchor_x,
            path,
        });
    }

    pub fn trigger_menu_item(&self, service: String, menu_path: String, item_id: i32) {
        let _ = self.cmd_tx.send(TrayCommand::TriggerMenuItem {
            service,
            menu_path,
            item_id,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sni_props_deserialize_from_getall_dict() {
        use zbus::zvariant::{serialized::Context, to_bytes, ObjectPath, LE};
        let mut map: HashMap<&str, Value<'_>> = HashMap::new();
        map.insert("Status", Value::from("NeedsAttention"));
        map.insert("Id", Value::from("steam"));
        map.insert("IconName", Value::from("steam_tray"));
        map.insert("ItemIsMenu", Value::from(true));
        map.insert(
            "Menu",
            Value::from(ObjectPath::try_from("/MenuBar").unwrap()),
        );
        map.insert(
            "IconPixmap",
            Value::from(vec![(2i32, 1i32, vec![255u8, 1, 2, 3, 255, 4, 5, 6])]),
        );
        // Unknown keys (ToolTip, Category, ...) must be ignored.
        map.insert("Category", Value::from("ApplicationStatus"));

        let encoded = to_bytes(Context::new_dbus(LE, 0), &map).unwrap();
        let (props, _) = encoded.deserialize::<SniProps>().unwrap();
        assert_eq!(props.status.as_deref(), Some("NeedsAttention"));
        assert_eq!(props.id.as_deref(), Some("steam"));
        assert_eq!(props.icon_name.as_deref(), Some("steam_tray"));
        assert_eq!(props.item_is_menu, Some(true));
        assert_eq!(props.menu.as_ref().map(|p| p.as_str()), Some("/MenuBar"));
        let pix = props.icon_pixmap.unwrap();
        assert_eq!(pix.len(), 1);
        assert_eq!((pix[0].0, pix[0].1, pix[0].2.len()), (2, 1, 8));
        assert!(props.title.is_none());
    }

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
        assert_eq!(
            split_sni_key(":1.42/org/ayatana/item"),
            (":1.42", "/org/ayatana/item")
        );
    }

    #[test]
    fn converts_argb32_pixmap_to_rgba() {
        let argb = [255u8, 10, 20, 30, 128, 40, 50, 60];
        let pix = sni_argb32_to_rgba(2, 1, &argb).expect("valid pixmap");
        assert_eq!(pix.rgba, vec![10, 20, 30, 255, 40, 50, 60, 128]);
    }

    #[test]
    fn trims_transparent_margins_and_computes_fill_ratio() {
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

    /// A program's error answer to a call.
    fn answer(name: &str) -> zbus::Error {
        let call = zbus::Message::method_call("/Item", "Activate")
            .unwrap()
            .build(&(1i32, 2i32))
            .unwrap();
        let reply = zbus::Message::error(&call.header(), name)
            .unwrap()
            .build(&"no such method")
            .unwrap();
        zbus::Error::from(reply)
    }

    #[test]
    fn middle_click_asks_for_the_second_action_not_for_the_menu() {
        let called = |methods, result: fn() -> zbus::Result<()>| {
            let mut names = Vec::new();
            call_first_offered(methods, |name| {
                names.push(name.to_string());
                result()
            });
            names
        };
        assert_eq!(called(MIDDLE_CLICK, || Ok(())), ["SecondaryActivate"]);
        assert_eq!(called(RIGHT_CLICK, || Ok(())), ["ContextMenu"]);
        let unknown = || Err(answer("org.freedesktop.DBus.Error.UnknownMethod"));
        assert_eq!(called(MIDDLE_CLICK, unknown), MIDDLE_CLICK);
        // Slow is not the same as missing: the action may still be on its way.
        let slow = || Err(answer("org.freedesktop.DBus.Error.NoReply"));
        assert_eq!(called(RIGHT_CLICK, slow), ["ContextMenu"]);
    }

    #[test]
    fn icons_without_activate_are_recognised() {
        let unknown = answer("org.freedesktop.DBus.Error.UnknownMethod");
        assert!(activate_not_offered(&unknown), "{unknown:?}");
        assert!(!activate_not_offered(&answer(
            "org.freedesktop.DBus.Error.NoReply"
        )));
        let slow = std::io::Error::from(std::io::ErrorKind::TimedOut);
        assert!(!activate_not_offered(&zbus::Error::from(slow)));
    }

    #[test]
    fn menu_items_with_children_are_submenus() {
        type Props<'a> = HashMap<&'a str, Value<'a>>;
        let item = |id: i32, props: Props<'static>, children: Vec<Value<'static>>| {
            OwnedValue::try_from(Value::from((id, props, children))).unwrap()
        };
        let label = |l: &'static str| HashMap::from([("label", Value::from(l))]);
        let child = Value::from((21i32, label("Office"), Vec::<Value<'_>>::new()));
        let mut lazy = label("Recent");
        lazy.insert("children-display", Value::from("submenu"));
        let entries = parse_menu_items(vec![
            item(1, label("_Settings"), Vec::new()),
            item(2, label("VPN Connections"), vec![child]),
            item(3, lazy, Vec::new()),
        ]);
        let entry = |id, label: &str, submenu| TrayMenuEntry::Item {
            id,
            label: label.into(),
            enabled: true,
            checked: false,
            submenu,
        };
        assert_eq!(
            entries,
            [
                entry(1, "Settings", false),
                entry(2, "VPN Connections", true),
                entry(3, "Recent", true),
            ]
        );
    }

    #[test]
    fn strips_dbusmenu_mnemonics() {
        assert_eq!(strip_mnemonic("_Take Screenshot"), "Take Screenshot");
        assert_eq!(strip_mnemonic("Foo__Bar"), "Foo_Bar");
    }
}
