//! Event sources that replace the system worker's periodic subprocess polling.
//!
//! Instead of spawning `nmcli`, `bluetoothctl`, `playerctl`, `wpctl` and the Python
//! `powerprofilesctl` every few seconds, the shell subscribes to change notifications:
//!
//! - **system bus:** `PropertiesChanged` from NetworkManager, BlueZ, power-profiles-daemon
//!   and UPower
//! - **session bus:** MPRIS `PropertiesChanged` + player `NameOwnerChanged`
//! - **audio:** one long-lived `pactl subscribe` child (works with PipeWire's pulse server)
//!
//! Each source records in [`EventCoverage`] whether it is live, so the worker keeps polling
//! only the sources that could not be subscribed (e.g. no BlueZ, no `pactl`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use tracing::debug;
use zbus::zvariant::OwnedValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysEvent {
    Net,
    Bluetooth,
    Media,
    Audio,
    Power,
    Battery,
    Time,
}

/// Which status sources are currently covered by live change notifications.
#[derive(Default)]
pub struct EventCoverage {
    pub net: AtomicBool,
    pub bluetooth: AtomicBool,
    pub media: AtomicBool,
    pub audio: AtomicBool,
    pub power: AtomicBool,
    pub time: AtomicBool,
    pub battery: AtomicBool,
}

impl EventCoverage {
    /// Whether everything but network and Bluetooth reports its changes.
    pub fn quick(&self) -> bool {
        self.media.load(Ordering::Relaxed)
            && self.audio.load(Ordering::Relaxed)
            && self.power.load(Ordering::Relaxed)
    }
}

/// Shared system-bus connection (one zbus executor thread for watcher + property reads).
pub fn system_bus() -> Option<&'static zbus::blocking::Connection> {
    static BUS: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
    BUS.get_or_init(|| zbus::blocking::Connection::system().ok())
        .as_ref()
}

const NM_RULE: &str = "type='signal',sender='org.freedesktop.NetworkManager',\
    interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'";
const BLUEZ_RULE: &str = "type='signal',sender='org.bluez',\
    interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'";
const PPD_RULE: &str = "type='signal',interface='org.freedesktop.DBus.Properties',\
    member='PropertiesChanged',path='/net/hadess/PowerProfiles'";
const PPD_UPOWER_RULE: &str = "type='signal',interface='org.freedesktop.DBus.Properties',\
    member='PropertiesChanged',path='/org/freedesktop/UPower/PowerProfiles'";
const TIMEDATE_RULE: &str = "type='signal',interface='org.freedesktop.DBus.Properties',\
    member='PropertiesChanged',path='/org/freedesktop/timedate1'";
const UPOWER_RULE: &str = "type='signal',sender='org.freedesktop.UPower',\
    interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'";
const MPRIS_PROPS_RULE: &str = "type='signal',interface='org.freedesktop.DBus.Properties',\
    member='PropertiesChanged',path='/org/mpris/MediaPlayer2'";
const MPRIS_OWNER_RULE: &str = "type='signal',sender='org.freedesktop.DBus',\
    interface='org.freedesktop.DBus',member='NameOwnerChanged',\
    arg0namespace='org.mpris.MediaPlayer2'";

/// Starts all watcher threads. `emit` is called (from watcher threads) for every relevant change.
pub fn spawn_watchers<F>(emit: F) -> Arc<EventCoverage>
where
    F: Fn(SysEvent) + Send + Sync + 'static,
{
    let cov = Arc::new(EventCoverage::default());
    let emit = Arc::new(emit);

    {
        let cov = Arc::clone(&cov);
        let emit = Arc::clone(&emit);
        let _ = thread::Builder::new()
            .name("vexel-sys-dbus".into())
            .spawn(move || {
                let Some(conn) = system_bus() else {
                    return;
                };
                let flags = [
                    (NM_RULE, &cov.net),
                    (BLUEZ_RULE, &cov.bluetooth),
                    (PPD_RULE, &cov.power),
                    (PPD_UPOWER_RULE, &cov.power),
                    (TIMEDATE_RULE, &cov.time),
                    (UPOWER_RULE, &cov.battery),
                ];
                watch_bus(conn, &flags, classify_system_signal, &*emit);
                for (_, flag) in flags {
                    flag.store(false, Ordering::Relaxed);
                }
            });
    }

    {
        let cov = Arc::clone(&cov);
        let emit = Arc::clone(&emit);
        let _ = thread::Builder::new()
            .name("vexel-sess-dbus".into())
            .spawn(move || {
                let Ok(conn) = zbus::blocking::Connection::session() else {
                    return;
                };
                let flags = [
                    (MPRIS_PROPS_RULE, &cov.media),
                    (MPRIS_OWNER_RULE, &cov.media),
                ];
                watch_bus(&conn, &flags, classify_session_signal, &*emit);
                cov.media.store(false, Ordering::Relaxed);
            });
    }

    {
        let cov = Arc::clone(&cov);
        let emit = Arc::clone(&emit);
        let _ = thread::Builder::new()
            .name("vexel-pactl-sub".into())
            .spawn(move || watch_pactl(&cov.audio, &*emit));
    }

    cov
}

fn watch_bus(
    conn: &zbus::blocking::Connection,
    rules: &[(&str, &AtomicBool)],
    classify: fn(&zbus::Message) -> Option<SysEvent>,
    emit: &(dyn Fn(SysEvent) + Send + Sync),
) {
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(conn) else {
        return;
    };
    // Create the stream before adding match rules so no early signal is missed.
    let iter = zbus::blocking::MessageIterator::from(conn);
    for (rule, flag) in rules {
        match zbus::MatchRule::try_from(*rule) {
            Ok(r) => match dbus.add_match_rule(r) {
                Ok(()) => flag.store(true, Ordering::Relaxed),
                Err(err) => debug!(rule, error = %err, "D-Bus AddMatch failed"),
            },
            Err(err) => debug!(rule, error = %err, "invalid D-Bus match rule"),
        }
    }
    for msg in iter {
        let Ok(msg) = msg else {
            continue;
        };
        if let Some(ev) = classify(&msg) {
            emit(ev);
        }
    }
}

type PropsChanged = (String, HashMap<String, OwnedValue>, Vec<String>);

fn properties_changed(msg: &zbus::Message) -> Option<PropsChanged> {
    let header = msg.header();
    if header.message_type() != zbus::message::Type::Signal
        || header.member().map(|m| m.as_str()) != Some("PropertiesChanged")
    {
        return None;
    }
    msg.body().deserialize::<PropsChanged>().ok()
}

fn has_any(changed: &HashMap<String, OwnedValue>, invalidated: &[String], keys: &[&str]) -> bool {
    keys.iter()
        .any(|k| changed.contains_key(*k) || invalidated.iter().any(|i| i == k))
}

fn classify_system_signal(msg: &zbus::Message) -> Option<SysEvent> {
    let (iface, changed, invalidated) = properties_changed(msg)?;
    classify_system_props(&iface, &changed, &invalidated)
}

/// Only property changes that affect what the shell shows trigger a refresh (e.g. Wi-Fi
/// access-point signal strength or BlueZ RSSI updates are ignored).
pub fn classify_system_props(
    iface: &str,
    changed: &HashMap<String, OwnedValue>,
    invalidated: &[String],
) -> Option<SysEvent> {
    let hit = |keys: &[&str]| has_any(changed, invalidated, keys);
    match iface {
        "org.freedesktop.NetworkManager"
            if hit(&[
                "State",
                "WirelessEnabled",
                "PrimaryConnection",
                "ActiveConnections",
            ]) =>
        {
            Some(SysEvent::Net)
        }
        "org.freedesktop.NetworkManager.Device" if hit(&["State", "ActiveConnection"]) => {
            Some(SysEvent::Net)
        }
        "org.bluez.Adapter1" if hit(&["Powered"]) => Some(SysEvent::Bluetooth),
        "org.bluez.Device1" if hit(&["Connected", "Alias", "Name"]) => Some(SysEvent::Bluetooth),
        "net.hadess.PowerProfiles" | "org.freedesktop.UPower.PowerProfiles"
            if hit(&["ActiveProfile"]) =>
        {
            Some(SysEvent::Power)
        }
        "org.freedesktop.UPower" if hit(&["OnBattery"]) => Some(SysEvent::Battery),
        "org.freedesktop.UPower.Device" if hit(&["State", "Percentage", "IsPresent"]) => {
            Some(SysEvent::Battery)
        }
        "org.freedesktop.timedate1" if hit(&["Timezone", "LocalRTC", "NTP", "TimeUSec"]) => {
            Some(SysEvent::Time)
        }
        _ => None,
    }
}

fn classify_session_signal(msg: &zbus::Message) -> Option<SysEvent> {
    let header = msg.header();
    if header.message_type() != zbus::message::Type::Signal {
        return None;
    }
    if header.member().map(|m| m.as_str()) == Some("NameOwnerChanged") {
        // Player appeared / vanished (arg0namespace already filtered to MPRIS names).
        return Some(SysEvent::Media);
    }
    let (iface, changed, invalidated) = properties_changed(msg)?;
    if iface == "org.mpris.MediaPlayer2.Player"
        && has_any(&changed, &invalidated, &["PlaybackStatus", "Metadata"])
    {
        return Some(SysEvent::Media);
    }
    None
}

/// `pactl subscribe` line → event. Only default-sink volume/mute (`sink`) and default-device
/// (`server`) changes matter; per-stream `sink-input` churn while audio plays is ignored.
pub fn classify_pactl_line(line: &str) -> Option<SysEvent> {
    let l = line.trim();
    if !l.starts_with("Event '") {
        return None;
    }
    if l.contains(" on sink #") || l.ends_with(" on server") || l.contains(" on server #") {
        return Some(SysEvent::Audio);
    }
    None
}

fn watch_pactl(flag: &AtomicBool, emit: &(dyn Fn(SysEvent) + Send + Sync)) {
    let mut backoff = Duration::from_secs(2);
    loop {
        let mut cmd = Command::new("pactl");
        cmd.arg("subscribe")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Terminate `pactl` together with this watcher thread / the shell.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let Ok(mut child) = cmd.spawn() else {
            // No pactl installed: leave audio uncovered (worker keeps polling it).
            flag.store(false, Ordering::Relaxed);
            return;
        };
        if let Some(stdout) = child.stdout.take() {
            flag.store(true, Ordering::Relaxed);
            // A (re)connect may have missed changes: resync once.
            emit(SysEvent::Audio);
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else {
                    break;
                };
                if let Some(ev) = classify_pactl_line(&line) {
                    emit(ev);
                }
                backoff = Duration::from_secs(2);
            }
        }
        flag.store(false, Ordering::Relaxed);
        let _ = child.kill();
        let _ = child.wait();
        // Pulse/PipeWire server restarted or not up yet: retry with backoff.
        thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// Reads the active power profile over D-Bus (no Python `powerprofilesctl` spawn).
pub fn read_power_profile_dbus() -> Option<String> {
    let conn = system_bus()?;
    for (dest, path, iface) in [
        (
            "org.freedesktop.UPower.PowerProfiles",
            "/org/freedesktop/UPower/PowerProfiles",
            "org.freedesktop.UPower.PowerProfiles",
        ),
        (
            "net.hadess.PowerProfiles",
            "/net/hadess/PowerProfiles",
            "net.hadess.PowerProfiles",
        ),
    ] {
        let Ok(builder) = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(conn)
            .destination(dest)
            .and_then(|b| b.path(path))
            .and_then(|b| b.interface(iface))
        else {
            continue;
        };
        let Ok(proxy) = builder
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
        else {
            continue;
        };
        if let Ok(profile) = proxy.get_property::<String>("ActiveProfile") {
            return Some(profile);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pactl_lines_only_track_sink_and_server() {
        assert_eq!(
            classify_pactl_line("Event 'change' on sink #48"),
            Some(SysEvent::Audio)
        );
        assert_eq!(
            classify_pactl_line("Event 'change' on server #0"),
            Some(SysEvent::Audio)
        );
        assert_eq!(
            classify_pactl_line("Event 'change' on server"),
            Some(SysEvent::Audio)
        );
        assert_eq!(
            classify_pactl_line("Event 'change' on sink-input #12"),
            None
        );
        assert_eq!(classify_pactl_line("Event 'new' on client #7"), None);
        assert_eq!(classify_pactl_line("garbage"), None);
    }

    #[test]
    fn system_props_filter_irrelevant_changes() {
        let mut changed = HashMap::new();
        changed.insert("Strength".to_string(), OwnedValue::from(42u8));
        assert_eq!(
            classify_system_props("org.freedesktop.NetworkManager.AccessPoint", &changed, &[]),
            None
        );
        assert_eq!(
            classify_system_props("org.freedesktop.NetworkManager.Device", &changed, &[]),
            None
        );
        changed.insert("State".to_string(), OwnedValue::from(100u32));
        assert_eq!(
            classify_system_props("org.freedesktop.NetworkManager.Device", &changed, &[]),
            Some(SysEvent::Net)
        );
        assert_eq!(
            classify_system_props("org.bluez.Adapter1", &HashMap::new(), &["Powered".into()]),
            Some(SysEvent::Bluetooth)
        );
        // Plugging in the charger shows at once; estimates that change all the time do not
        // count.
        assert_eq!(
            classify_system_props(
                "org.freedesktop.UPower",
                &HashMap::new(),
                &["OnBattery".into()]
            ),
            Some(SysEvent::Battery)
        );
        assert_eq!(
            classify_system_props(
                "org.freedesktop.UPower.Device",
                &HashMap::new(),
                &["EnergyRate".into(), "TimeToEmpty".into()]
            ),
            None
        );
        assert_eq!(
            classify_system_props(
                "org.freedesktop.UPower.Device",
                &HashMap::new(),
                &["State".into()]
            ),
            Some(SysEvent::Battery)
        );
        assert_eq!(
            classify_system_props(
                "org.freedesktop.timedate1",
                &HashMap::new(),
                &["Timezone".into()]
            ),
            Some(SysEvent::Time)
        );
    }
}
