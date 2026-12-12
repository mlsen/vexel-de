use std::fs;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetKind {
    Ethernet,
    Wifi,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryStatus {
    pub percent: u8,
    pub charging: bool,
    pub full: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BluetoothStatus {
    pub available: bool,
    pub powered: bool,
    pub connected_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemStatus {
    pub volume_pct: u8,
    pub muted: bool,
    pub audio_available: bool,
    pub net_kind: NetKind,
    pub net_label: String,
    pub wifi_enabled: bool,
    pub brightness_pct: Option<u8>,
    pub battery: Option<BatteryStatus>,
    pub bluetooth: BluetoothStatus,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            volume_pct: 65,
            muted: false,
            audio_available: false,
            net_kind: NetKind::Offline,
            net_label: "Offline".to_string(),
            wifi_enabled: false,
            brightness_pct: None,
            battery: None,
            bluetooth: BluetoothStatus::default(),
        }
    }
}

enum SysCmd {
    Refresh,
    SetVolume(u8),
    ToggleMute,
    ToggleWifi(bool),
    SetBrightness(u8),
    ToggleBluetooth(bool),
}

/// Non-blocking background worker so `wpctl` / `pactl` / `nmcli` subprocesses NEVER stall
/// the Wayland shell UI thread (keeps slider drag and taskbar clicks silky smooth!).
pub struct SystemWorker {
    cmd_tx: Sender<SysCmd>,
    status_rx: Receiver<SystemStatus>,
}

impl SystemWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SysCmd>();
        let (status_tx, status_rx) = mpsc::channel::<SystemStatus>();

        let _ = thread::Builder::new()
            .name("vexel-sys-worker".into())
            .spawn(move || {
                // Initial async status fetch
                let mut last_bt = read_bluetooth_status();
                let mut idle_tick: u32 = 0;
                let _ = status_tx.send(query_system_status_with_bt(last_bt.clone()));

                loop {
                    let mut is_idle_poll = false;
                    let first = match cmd_rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(cmd) => Some(cmd),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            is_idle_poll = true;
                            Some(SysCmd::Refresh)
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };

                    // Coalesce bursts (e.g. rapid volume/brightness slider dragging!)
                    let mut pending_vol: Option<u8> = None;
                    let mut pending_bright: Option<u8> = None;
                    let mut toggle_mute = false;
                    let mut toggle_wifi_arg: Option<bool> = None;
                    let mut toggle_bt_arg: Option<bool> = None;
                    let mut want_refresh = false;

                    let mut handle = |c: SysCmd| match c {
                        SysCmd::Refresh => want_refresh = true,
                        SysCmd::SetVolume(v) => pending_vol = Some(v),
                        SysCmd::ToggleMute => toggle_mute = !toggle_mute,
                        SysCmd::ToggleWifi(cur) => toggle_wifi_arg = Some(cur),
                        SysCmd::SetBrightness(b) => pending_bright = Some(b),
                        SysCmd::ToggleBluetooth(cur) => toggle_bt_arg = Some(cur),
                    };

                    if let Some(c) = first {
                        handle(c);
                    }
                    while let Ok(c) = cmd_rx.try_recv() {
                        is_idle_poll = false;
                        handle(c);
                    }

                    if let Some(pct) = pending_vol {
                        set_audio_volume_blocking(pct);
                        want_refresh = true;
                    }
                    if let Some(pct) = pending_bright {
                        set_brightness_blocking(pct);
                        want_refresh = true;
                    }
                    if toggle_mute {
                        toggle_audio_mute_blocking();
                        want_refresh = true;
                    }
                    if let Some(cur) = toggle_wifi_arg {
                        toggle_wifi_blocking(cur);
                        want_refresh = true;
                    }
                    if let Some(cur) = toggle_bt_arg {
                        toggle_bluetooth_blocking(cur);
                        want_refresh = true;
                    }
                    if want_refresh {
                        idle_tick = idle_tick.wrapping_add(1);
                        // Avoid spawning bluetoothctl every 5s in idle; refresh BT on demand or every 15s
                        if !is_idle_poll || toggle_bt_arg.is_some() || idle_tick.is_multiple_of(3) {
                            last_bt = read_bluetooth_status();
                        }
                        if status_tx.send(query_system_status_with_bt(last_bt.clone())).is_err() {
                            break;
                        }
                    }
                }
            });

        Self { cmd_tx, status_rx }
    }

    pub fn request_refresh(&self) {
        let _ = self.cmd_tx.send(SysCmd::Refresh);
    }

    pub fn set_volume(&self, pct: u8) {
        let _ = self.cmd_tx.send(SysCmd::SetVolume(pct.min(100)));
    }

    pub fn toggle_mute(&self) {
        let _ = self.cmd_tx.send(SysCmd::ToggleMute);
    }

    pub fn toggle_wifi(&self, currently_enabled: bool) {
        let _ = self.cmd_tx.send(SysCmd::ToggleWifi(currently_enabled));
    }

    pub fn set_brightness(&self, pct: u8) {
        let _ = self.cmd_tx.send(SysCmd::SetBrightness(pct.clamp(5, 100)));
    }

    pub fn toggle_bluetooth(&self, currently_powered: bool) {
        let _ = self.cmd_tx.send(SysCmd::ToggleBluetooth(currently_powered));
    }

    pub fn poll_latest(&self) -> Option<SystemStatus> {
        let mut latest = None;
        while let Ok(st) = self.status_rx.try_recv() {
            latest = Some(st);
        }
        latest
    }
}

fn query_system_status_with_bt(bluetooth: BluetoothStatus) -> SystemStatus {
    let mut st = SystemStatus::default();

    if let Some((vol, muted)) = read_audio_wpctl().or_else(read_audio_pactl) {
        st.volume_pct = vol;
        st.muted = muted;
        st.audio_available = true;
    }

    if let Some((kind, label, wifi_on)) = read_network_nmcli().or_else(read_network_sysfs) {
        st.net_kind = kind;
        st.net_label = label;
        st.wifi_enabled = wifi_on;
    }

    st.brightness_pct = read_backlight_pct();
    st.battery = read_battery_status();
    st.bluetooth = bluetooth;
    st
}

#[allow(dead_code)]
pub fn query_system_status() -> SystemStatus {
    query_system_status_with_bt(read_bluetooth_status())
}

fn read_audio_wpctl() -> Option<(u8, bool)> {
    let out = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_volume(&s)
}

pub fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let muted = output.contains("[MUTED]");
    let after = output.split("Volume:").nth(1)?;
    let num_str = after.split_whitespace().next()?;
    let val: f32 = num_str.parse().ok()?;
    let pct = (val * 100.0).round().clamp(0.0, 100.0) as u8;
    Some((pct, muted))
}

fn read_audio_pactl() -> Option<(u8, bool)> {
    let vol_out = Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
        .ok()?;
    if !vol_out.status.success() {
        return None;
    }
    let vol_s = String::from_utf8_lossy(&vol_out.stdout);
    let pct = parse_pactl_volume(&vol_s)?;

    let muted = Command::new("pactl")
        .args(["get-sink-mute", "@DEFAULT_SINK@"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("yes"))
        .unwrap_or(false);

    Some((pct, muted))
}

pub fn parse_pactl_volume(output: &str) -> Option<u8> {
    for tok in output.split_whitespace() {
        if let Some(num) = tok.strip_suffix('%') {
            if let Ok(v) = num.parse::<u16>() {
                return Some(v.min(100) as u8);
            }
        }
    }
    None
}

fn set_audio_volume_blocking(pct: u8) {
    let clamped = pct.min(100);
    let wp_arg = format!("{:.2}", clamped as f32 / 100.0);
    if Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &wp_arg])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        let _ = Command::new("wpctl")
            .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
            .status();
        return;
    }
    let _ = Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{clamped}%")])
        .status();
    let _ = Command::new("pactl")
        .args(["set-sink-mute", "@DEFAULT_SINK@", "0"])
        .status();
}

fn toggle_audio_mute_blocking() {
    if Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return;
    }
    let _ = Command::new("pactl")
        .args(["set-sink-mute", "@DEFAULT_SINK@", "toggle"])
        .status();
}

fn read_network_nmcli() -> Option<(NetKind, String, bool)> {
    let wifi_on = Command::new("nmcli")
        .args(["radio", "wifi"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("enabled"))
        .unwrap_or(false);

    let out = Command::new("nmcli")
        .args(["-t", "-f", "TYPE,STATE,CONNECTION", "device"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let mut wifi_match: Option<String> = None;
    let mut eth_match: Option<String> = None;

    for line in s.lines() {
        let mut parts = line.splitn(3, ':');
        let dev_type = parts.next().unwrap_or("");
        let state = parts.next().unwrap_or("");
        let conn = parts.next().unwrap_or("").trim();
        if state != "connected" {
            continue;
        }
        match dev_type {
            "wifi" => {
                wifi_match = Some(if conn.is_empty() {
                    "Wi-Fi".to_string()
                } else {
                    conn.to_string()
                });
            }
            "ethernet" => {
                eth_match = Some(if conn.is_empty() {
                    "Ethernet".to_string()
                } else {
                    conn.to_string()
                });
            }
            _ => {}
        }
    }

    if let Some(label) = wifi_match {
        Some((NetKind::Wifi, label, wifi_on))
    } else if let Some(label) = eth_match {
        Some((NetKind::Ethernet, label, wifi_on))
    } else {
        Some((NetKind::Offline, "Offline".to_string(), wifi_on))
    }
}

fn read_network_sysfs() -> Option<(NetKind, String, bool)> {
    let entries = fs::read_dir("/sys/class/net").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "lo" || name.starts_with("docker") || name.starts_with("veth") || name.starts_with("virbr") {
            continue;
        }
        let state = fs::read_to_string(entry.path().join("operstate"))
            .unwrap_or_default()
            .trim()
            .to_string();
        if state == "up" {
            let is_wifi = entry.path().join("wireless").exists();
            return Some((
                if is_wifi { NetKind::Wifi } else { NetKind::Ethernet },
                if is_wifi { "Wi-Fi".to_string() } else { format!("LAN ({name})") },
                is_wifi,
            ));
        }
    }
    Some((NetKind::Offline, "Offline".to_string(), false))
}

fn toggle_wifi_blocking(currently_enabled: bool) {
    let target = if currently_enabled { "off" } else { "on" };
    let _ = Command::new("nmcli").args(["radio", "wifi", target]).status();
}

fn read_backlight_pct() -> Option<u8> {
    let entries = fs::read_dir("/sys/class/backlight").ok()?;
    for entry in entries.flatten() {
        let cur: u64 = fs::read_to_string(entry.path().join("brightness"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let max: u64 = fs::read_to_string(entry.path().join("max_brightness"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        if let Some(pct) = (cur * 100 + max / 2).checked_div(max) {
            return Some(pct.min(100) as u8);
        }
    }
    None
}

fn set_brightness_blocking(pct: u8) {
    let clamped = pct.clamp(5, 100);
    if Command::new("brightnessctl")
        .args(["set", &format!("{clamped}%")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return;
    }
    if let Ok(entries) = fs::read_dir("/sys/class/backlight") {
        for entry in entries.flatten() {
            let max: u64 = match fs::read_to_string(entry.path().join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                Some(v) if v > 0 => v,
                _ => continue,
            };
            let target = ((max * clamped as u64 + 50) / 100).max(1).min(max);
            if fs::write(entry.path().join("brightness"), target.to_string()).is_ok() {
                return;
            }
        }
    }
}

/// Aggregates one or more system batteries (e.g. ThinkPad single or dual-battery packs)
/// while skipping HID mouse/keyboard device batteries (`scope == "Device"`).
pub fn aggregate_batteries(samples: &[(u8, u64, &str)]) -> Option<BatteryStatus> {
    if samples.is_empty() {
        return None;
    }
    let total_weight: u64 = samples.iter().map(|(_, w, _)| *w).sum();
    let weighted: u64 = samples.iter().map(|(c, w, _)| (*c as u64) * (*w)).sum();
    let pct = (weighted + total_weight / 2)
        .checked_div(total_weight)
        .unwrap_or_else(|| {
            let sum: u64 = samples.iter().map(|(c, _, _)| *c as u64).sum();
            (sum + samples.len() as u64 / 2) / samples.len() as u64
        })
        .min(100) as u8;
    let charging = samples
        .iter()
        .any(|(_, _, s)| s.eq_ignore_ascii_case("Charging"));
    let all_full = samples
        .iter()
        .all(|(_, _, s)| s.eq_ignore_ascii_case("Full") || (s.eq_ignore_ascii_case("Not charging") && pct >= 95));
    Some(BatteryStatus {
        percent: pct,
        charging,
        full: all_full && !charging,
    })
}

fn read_battery_status() -> Option<BatteryStatus> {
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    let mut raw: Vec<(u8, u64, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
        if !kind.trim().eq_ignore_ascii_case("Battery") {
            continue;
        }
        if let Ok(scope) = fs::read_to_string(path.join("scope")) {
            if scope.trim().eq_ignore_ascii_case("Device") {
                continue;
            }
        }
        let Ok(cap_str) = fs::read_to_string(path.join("capacity")) else {
            continue;
        };
        let Ok(cap) = cap_str.trim().parse::<u8>() else {
            continue;
        };
        let weight = fs::read_to_string(path.join("energy_full"))
            .or_else(|_| fs::read_to_string(path.join("charge_full")))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let status = fs::read_to_string(path.join("status"))
            .unwrap_or_default()
            .trim()
            .to_string();
        raw.push((cap.min(100), weight, status));
    }
    let refs: Vec<(u8, u64, &str)> = raw.iter().map(|(c, w, s)| (*c, *w, s.as_str())).collect();
    aggregate_batteries(&refs)
}

pub fn parse_bluetoothctl_powered(output: &str) -> bool {
    output.lines().any(|l| {
        let t = l.trim();
        t.eq_ignore_ascii_case("Powered: yes")
    })
}

pub fn parse_bluetoothctl_connected(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        // Format: "Device AA:BB:CC:DD:EE:FF ThinkPad Headphones"
        if let Some(rest) = trimmed.strip_prefix("Device ") {
            if let Some((_, name)) = rest.split_once(' ') {
                let name = name.trim();
                if !name.is_empty() {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn read_bluetooth_status() -> BluetoothStatus {
    let has_adapter = fs::read_dir("/sys/class/bluetooth")
        .ok()
        .map(|it| {
            it.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("hci"))
        })
        .unwrap_or(false);
    if !has_adapter {
        return BluetoothStatus::default();
    }
    let powered = Command::new("bluetoothctl")
        .arg("show")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_bluetoothctl_powered(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false);
    let connected_name = if powered {
        Command::new("bluetoothctl")
            .args(["devices", "Connected"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_bluetoothctl_connected(&String::from_utf8_lossy(&o.stdout)))
    } else {
        None
    };
    BluetoothStatus {
        available: true,
        powered,
        connected_name,
    }
}

fn toggle_bluetooth_blocking(currently_powered: bool) {
    let target = if currently_powered { "off" } else { "on" };
    let _ = Command::new("bluetoothctl")
        .args(["power", target])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpctl_and_pactl_volumes() {
        assert_eq!(parse_wpctl_volume("Volume: 0.72\n"), Some((72, false)));
        assert_eq!(parse_wpctl_volume("Volume: 0.45 [MUTED]\n"), Some((45, true)));
        assert_eq!(
            parse_pactl_volume("Volume: front-left: 42598 /  65% / -11.20 dB,   front-right: 42598 /  65%"),
            Some(65)
        );
    }

    #[test]
    fn aggregates_single_and_dual_batteries() {
        assert_eq!(aggregate_batteries(&[]), None);
        let single = aggregate_batteries(&[(84, 57_000_000, "Discharging")]).unwrap();
        assert_eq!(single.percent, 84);
        assert!(!single.charging);
        assert!(!single.full);

        let dual = aggregate_batteries(&[(50, 24_000, "Charging"), (100, 48_000, "Full")]).unwrap();
        assert_eq!(dual.percent, 83);
        assert!(dual.charging);
        assert!(!dual.full);
    }

    #[test]
    fn parses_bluetoothctl_output() {
        assert!(parse_bluetoothctl_powered("Controller AA:BB\n\tPowered: yes\n"));
        assert!(!parse_bluetoothctl_powered("Controller AA:BB\n\tPowered: no\n"));
        assert_eq!(
            parse_bluetoothctl_connected("Device 11:22:33:44:55:66 Sony WH-1000XM5\n"),
            Some("Sony WH-1000XM5".to_string())
        );
    }
}
