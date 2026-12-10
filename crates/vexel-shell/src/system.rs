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
pub struct SystemStatus {
    pub volume_pct: u8,
    pub muted: bool,
    pub audio_available: bool,
    pub net_kind: NetKind,
    pub net_label: String,
    pub wifi_enabled: bool,
    pub brightness_pct: Option<u8>,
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
        }
    }
}

enum SysCmd {
    Refresh,
    SetVolume(u8),
    ToggleMute,
    ToggleWifi(bool),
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
                let _ = status_tx.send(query_system_status());

                loop {
                    let first = match cmd_rx.recv_timeout(Duration::from_secs(3)) {
                        Ok(cmd) => Some(cmd),
                        Err(mpsc::RecvTimeoutError::Timeout) => Some(SysCmd::Refresh),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };

                    // Coalesce bursts (e.g. rapid volume slider dragging!)
                    let mut pending_vol: Option<u8> = None;
                    let mut toggle_mute = false;
                    let mut toggle_wifi_arg: Option<bool> = None;
                    let mut want_refresh = false;

                    let mut handle = |c: SysCmd| match c {
                        SysCmd::Refresh => want_refresh = true,
                        SysCmd::SetVolume(v) => pending_vol = Some(v),
                        SysCmd::ToggleMute => toggle_mute = !toggle_mute,
                        SysCmd::ToggleWifi(cur) => toggle_wifi_arg = Some(cur),
                    };

                    if let Some(c) = first {
                        handle(c);
                    }
                    while let Ok(c) = cmd_rx.try_recv() {
                        handle(c);
                    }

                    if let Some(pct) = pending_vol {
                        set_audio_volume_blocking(pct);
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
                    if want_refresh {
                        if status_tx.send(query_system_status()).is_err() {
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

    pub fn poll_latest(&self) -> Option<SystemStatus> {
        let mut latest = None;
        while let Ok(st) = self.status_rx.try_recv() {
            latest = Some(st);
        }
        latest
    }
}

pub fn query_system_status() -> SystemStatus {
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
    st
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
        return;
    }
    let _ = Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{clamped}%")])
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
        if max > 0 {
            return Some(((cur * 100 + max / 2) / max).min(100) as u8);
        }
    }
    None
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
}
