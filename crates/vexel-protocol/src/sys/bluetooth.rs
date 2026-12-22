use std::collections::HashSet;
use std::fs;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{cmd_result_msg, run_cmd_timeout};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothDevice {
    pub mac: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
    pub trusted: bool,
    pub icon: String,
    pub battery_pct: Option<u8>,
}

impl BluetoothDevice {
    /// [`Self::kind_badge`] in the user's language.
    pub fn kind_label(&self) -> String {
        vexel_i18n::t(match self.kind_badge() {
            "AUDIO" => "sys.bluetooth.kind_audio",
            "MOUSE" => "sys.bluetooth.kind_mouse",
            "KEYBD" => "sys.bluetooth.kind_keyboard",
            "PHONE" => "sys.bluetooth.kind_phone",
            "GAME" => "sys.bluetooth.kind_game",
            "PC" => "sys.bluetooth.kind_computer",
            _ => "sys.bluetooth.kind_other",
        })
    }

    pub fn kind_badge(&self) -> &'static str {
        let ic = self.icon.to_ascii_lowercase();
        if ic.contains("headphone") || ic.contains("headset") || ic.contains("audio") {
            "AUDIO"
        } else if ic.contains("mouse") {
            "MOUSE"
        } else if ic.contains("keyboard") {
            "KEYBD"
        } else if ic.contains("phone") {
            "PHONE"
        } else if ic.contains("gaming") || ic.contains("joypad") {
            "GAME"
        } else if ic.contains("computer") {
            "PC"
        } else {
            "BT"
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BluetoothSnapshot {
    pub available: bool,
    pub powered: bool,
    pub discoverable: bool,
    pub adapter_name: String,
    pub devices: Vec<BluetoothDevice>,
}

/// Parses `bluetoothctl show` for powered, discoverable, and adapter alias/name.
pub fn parse_adapter_show(output: &str) -> (bool, bool, String) {
    let mut powered = false;
    let mut discoverable = false;
    let mut alias = String::new();
    let mut name = String::new();
    for line in output.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Powered:") {
            powered = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("Discoverable:") {
            discoverable = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("Alias:") {
            alias = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Name:") {
            name = v.trim().to_string();
        }
    }
    let label = if !alias.is_empty() { alias } else { name };
    (powered, discoverable, label)
}

/// Parses `bluetoothctl devices [Paired|Connected|Trusted]` lines (`Device AA:BB:... Name`).
pub fn parse_device_lines(output: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Device ") else {
            continue;
        };
        let Some((mac, name)) = rest.split_once(' ') else {
            continue;
        };
        let mac = mac.trim();
        let name = name.trim();
        if mac.len() >= 11 && mac.contains(':') {
            out.push((
                mac.to_string(),
                if name.is_empty() {
                    mac.to_string()
                } else {
                    name.to_string()
                },
            ));
        }
    }
    out
}

/// Parses `bluetoothctl info <MAC>` for Icon and Battery Percentage (`0x50 (80)`).
pub fn parse_device_info_extras(output: &str) -> (String, Option<u8>) {
    let mut icon = String::new();
    let mut battery_pct = None;
    for line in output.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Icon:") {
            icon = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Battery Percentage:") {
            // Format: "0x55 (85)"
            if let Some(s) = v.find('(') {
                if let Some(e) = v[s + 1..].find(')') {
                    if let Ok(pct) = v[s + 1..s + 1 + e].trim().parse::<u8>() {
                        battery_pct = Some(pct.min(100));
                    }
                }
            }
        }
    }
    (icon, battery_pct)
}

pub fn has_bluetooth_adapter() -> bool {
    fs::read_dir("/sys/class/bluetooth")
        .ok()
        .map(|it| {
            it.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("hci"))
        })
        .unwrap_or(false)
}

pub fn query_bluetooth_snapshot() -> BluetoothSnapshot {
    let mut snap = BluetoothSnapshot::default();
    if !has_bluetooth_adapter() {
        return snap;
    }
    let t = Duration::from_millis(1600);
    let Some(show_out) = run_cmd_timeout("bluetoothctl", &["show"], t) else {
        return snap;
    };
    if !show_out.status.success() {
        return snap;
    }
    snap.available = true;
    let (powered, discoverable, adapter_name) =
        parse_adapter_show(&String::from_utf8_lossy(&show_out.stdout));
    snap.powered = powered;
    snap.discoverable = discoverable;
    snap.adapter_name = adapter_name;

    if !powered {
        return snap;
    }

    let all = run_cmd_timeout("bluetoothctl", &["devices"], t)
        .filter(|o| o.status.success())
        .map(|o| parse_device_lines(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    let paired_set: HashSet<String> = run_cmd_timeout("bluetoothctl", &["devices", "Paired"], t)
        .filter(|o| o.status.success())
        .map(|o| {
            parse_device_lines(&String::from_utf8_lossy(&o.stdout))
                .into_iter()
                .map(|(m, _)| m)
                .collect()
        })
        .unwrap_or_default();
    let conn_set: HashSet<String> = run_cmd_timeout("bluetoothctl", &["devices", "Connected"], t)
        .filter(|o| o.status.success())
        .map(|o| {
            parse_device_lines(&String::from_utf8_lossy(&o.stdout))
                .into_iter()
                .map(|(m, _)| m)
                .collect()
        })
        .unwrap_or_default();
    let trust_set: HashSet<String> = run_cmd_timeout("bluetoothctl", &["devices", "Trusted"], t)
        .filter(|o| o.status.success())
        .map(|o| {
            parse_device_lines(&String::from_utf8_lossy(&o.stdout))
                .into_iter()
                .map(|(m, _)| m)
                .collect()
        })
        .unwrap_or_default();

    let mut devices = Vec::with_capacity(all.len());
    for (mac, name) in all {
        let paired = paired_set.contains(&mac);
        let connected = conn_set.contains(&mac);
        let trusted = trust_set.contains(&mac);
        let (icon, battery_pct) = if paired || connected {
            run_cmd_timeout("bluetoothctl", &["info", &mac], Duration::from_millis(800))
                .filter(|o| o.status.success())
                .map(|o| parse_device_info_extras(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or_default()
        } else {
            (String::new(), None)
        };
        devices.push(BluetoothDevice {
            mac,
            name,
            paired,
            connected,
            trusted,
            icon,
            battery_pct,
        });
    }

    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
    });
    snap.devices = devices;
    snap
}

pub fn set_powered(on: bool) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "bluetoothctl",
            &["power", if on { "on" } else { "off" }],
            Duration::from_millis(2500),
        ),
        &vexel_i18n::t(if on {
            "sys.bluetooth.enabled"
        } else {
            "sys.bluetooth.disabled"
        }),
    )
}

pub fn set_discoverable(on: bool) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "bluetoothctl",
            &["discoverable", if on { "on" } else { "off" }],
            Duration::from_millis(2000),
        ),
        &vexel_i18n::t(if on {
            "sys.bluetooth.discoverable_on"
        } else {
            "sys.bluetooth.discoverable_off"
        }),
    )
}

pub fn scan_for_devices(seconds: u8) -> BluetoothSnapshot {
    let secs = seconds.clamp(2, 12);
    let secs_str = secs.to_string();
    let _ = run_cmd_timeout(
        "bluetoothctl",
        &["--timeout", &secs_str, "scan", "on"],
        Duration::from_secs(secs as u64 + 2),
    );
    query_bluetooth_snapshot()
}

pub fn connect_device(mac: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("bluetoothctl", &["connect", mac], Duration::from_secs(12)),
        &vexel_i18n::tf("sys.bluetooth.connected", &[("name", mac)]),
    )
}

pub fn disconnect_device(mac: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("bluetoothctl", &["disconnect", mac], Duration::from_secs(6)),
        &vexel_i18n::tf("sys.bluetooth.disconnected", &[("name", mac)]),
    )
}

pub fn pair_and_connect(mac: &str) -> Result<String, String> {
    let _ = run_cmd_timeout("bluetoothctl", &["pair", mac], Duration::from_secs(15));
    let _ = run_cmd_timeout("bluetoothctl", &["trust", mac], Duration::from_secs(4));
    cmd_result_msg(
        run_cmd_timeout("bluetoothctl", &["connect", mac], Duration::from_secs(12)),
        &vexel_i18n::tf("sys.bluetooth.paired", &[("name", mac)]),
    )
}

pub fn set_trusted(mac: &str, trusted: bool) -> Result<String, String> {
    let cmd = if trusted { "trust" } else { "untrust" };
    cmd_result_msg(
        run_cmd_timeout("bluetoothctl", &[cmd, mac], Duration::from_secs(4)),
        &vexel_i18n::t(if trusted {
            "sys.bluetooth.trusted"
        } else {
            "sys.bluetooth.untrusted"
        }),
    )
}

pub fn remove_device(mac: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("bluetoothctl", &["remove", mac], Duration::from_secs(6)),
        &vexel_i18n::tf("sys.bluetooth.removed", &[("name", mac)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bluetoothctl_show_devices_and_info() {
        let show = "\
Controller AA:BB:CC:DD:EE:FF (public)
\tName: thinkpad
\tAlias: VEXEL-ThinkPad
\tPowered: yes
\tDiscoverable: no
";
        let (pow, disc, alias) = parse_adapter_show(show);
        assert!(pow);
        assert!(!disc);
        assert_eq!(alias, "VEXEL-ThinkPad");

        let devs = parse_device_lines(
            "Device 11:22:33:44:55:66 Sony WH-1000XM5\nDevice AA:11:22:33:44:55 MX Master 3S\n",
        );
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].0, "11:22:33:44:55:66");
        assert_eq!(devs[0].1, "Sony WH-1000XM5");

        let info = "\
Device 11:22:33:44:55:66 (public)
\tIcon: audio-headphones
\tBattery Percentage: 0x55 (85)
";
        let (icon, bat) = parse_device_info_extras(info);
        assert_eq!(icon, "audio-headphones");
        assert_eq!(bat, Some(85));
    }
}
