use std::fs;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use vexel_protocol::sys::audio::{self, AudioSnapshot};
use vexel_protocol::sys::bluetooth::{self, BluetoothSnapshot};
use vexel_protocol::sys::network::{self, NetworkSnapshot};
use vexel_protocol::sys::power::{self, PowerProfile};

use crate::sys_events::{self, EventCoverage, SysEvent};

/// Runs a subprocess with `LC_ALL=C` and a strict timeout so a stalled `bluetoothd`/NM/PipeWire
/// daemon can never hang `SystemWorker` (and localized `nmcli` output parses reliably).
fn run_cmd_output_timeout(prog: &str, args: &[&str], timeout: Duration) -> Option<Output> {
    let mut child = Command::new(prog)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let _ = thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out_bytes = rx.recv_timeout(Duration::from_millis(50)).unwrap_or_default();
                return Some(Output {
                    status,
                    stdout: out_bytes,
                    stderr: Vec::new(),
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn run_cmd_status_timeout(prog: &str, args: &[&str], timeout: Duration) -> bool {
    run_cmd_output_timeout(prog, args, timeout)
        .map(|o| o.status.success())
        .unwrap_or(false)
}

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
pub struct MediaStatus {
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub player: String,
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
    pub media: Option<MediaStatus>,
    pub power_profile: Option<PowerProfile>,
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
            media: None,
            power_profile: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetUpdate {
    pub snapshot: NetworkSnapshot,
    pub message: Option<(bool, String)>,
}

#[derive(Debug, Clone)]
pub struct BtUpdate {
    pub snapshot: BluetoothSnapshot,
    pub message: Option<(bool, String)>,
}

enum SysCmd {
    Refresh,
    /// Periodic safety-net tick (battery/backlight via sysfs + polling of uncovered sources).
    IdleTick,
    /// A D-Bus / `pactl subscribe` change notification.
    Event(SysEvent),
    SetVolume(u8),
    ToggleMute,
    ToggleMicMute,
    MediaControl(&'static str),
    ToggleWifi(bool),
    SetBrightness(u8),
    ToggleBluetooth(bool),
    RefreshNetwork { rescan: bool },
    ConnectWifi { ssid: String, password: Option<String> },
    DisconnectNetDevice(String),
    ToggleVpn { uuid: String, active: bool },
    RefreshBluetooth { scan: bool },
    ConnectBt(String),
    DisconnectBt(String),
    PairBt(String),
    RefreshAudio,
    SetDefaultSink(String),
    SetDefaultSource(String),
    SetPowerProfile(PowerProfile),
}

/// Non-blocking background worker so `wpctl` / `pactl` / `nmcli` subprocesses NEVER stall
/// the Wayland shell UI thread (keeps slider drag and taskbar clicks silky smooth!).
pub struct SystemWorker {
    cmd_tx: Sender<SysCmd>,
    status_rx: Receiver<SystemStatus>,
    net_rx: Receiver<NetUpdate>,
    bt_rx: Receiver<BtUpdate>,
    audio_rx: Receiver<AudioSnapshot>,
}

impl SystemWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SysCmd>();
        let event_tx = cmd_tx.clone();
        let (status_tx, status_rx) = mpsc::channel::<SystemStatus>();
        let (net_tx, net_rx) = mpsc::channel::<NetUpdate>();
        let (bt_tx, bt_rx) = mpsc::channel::<BtUpdate>();
        let (audio_tx, audio_rx) = mpsc::channel::<AudioSnapshot>();

        let _ = thread::Builder::new()
            .name("vexel-sys-worker".into())
            .spawn(move || {
                // Change notifications replace periodic nmcli/wpctl/playerctl/bluetoothctl/
                // powerprofilesctl spawns; sources that cannot be subscribed keep being polled.
                let coverage: Arc<EventCoverage> = {
                    let tx = event_tx.clone();
                    sys_events::spawn_watchers(move |ev| {
                        let _ = tx.send(SysCmd::Event(ev));
                    })
                };

                // Initial async status fetch
                let mut last_bt = read_bluetooth_status();
                let mut last_status = query_system_status_with_bt(last_bt.clone());
                let mut idle_tick: u32 = 0;
                let _ = status_tx.send(last_status.clone());
                crate::wake::notify();

                loop {
                    // Explicit user commands and change events still wake immediately (0ms).
                    let idle_interval = if coverage.all() {
                        Duration::from_secs(60)
                    } else {
                        Duration::from_secs(10)
                    };
                    let first = match cmd_rx.recv_timeout(idle_interval) {
                        Ok(cmd) => Some(cmd),
                        Err(mpsc::RecvTimeoutError::Timeout) => Some(SysCmd::IdleTick),
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    // Signals tend to arrive in bursts (NM state machine, track change):
                    // give them a moment to coalesce into one refresh.
                    if matches!(first, Some(SysCmd::Event(_))) {
                        thread::sleep(Duration::from_millis(150));
                    }

                    // Coalesce bursts (e.g. rapid volume/brightness slider dragging!)
                    let mut pending_vol: Option<u8> = None;
                    let mut pending_bright: Option<u8> = None;
                    let mut toggle_mute = false;
                    let mut toggle_mic = false;
                    let mut media_ctrl: Option<&'static str> = None;
                    let mut toggle_wifi_arg: Option<bool> = None;
                    let mut toggle_bt_arg: Option<bool> = None;
                    let mut want_full_refresh = false;
                    let mut want_audio_refresh = false;
                    let mut want_bright_refresh = false;
                    let mut want_media_refresh = false;
                    let mut want_net_refresh: Option<bool> = None;
                    let mut net_connect: Option<(String, Option<String>)> = None;
                    let mut net_disconnect: Option<String> = None;
                    let mut vpn_toggle: Option<(String, bool)> = None;
                    let mut want_bt_refresh: Option<bool> = None;
                    let mut bt_connect: Option<String> = None;
                    let mut bt_disconnect: Option<String> = None;
                    let mut bt_pair: Option<String> = None;
                    let mut want_audio_snap = false;
                    let mut set_sink: Option<String> = None;
                    let mut set_source: Option<String> = None;
                    let mut set_power_prof: Option<PowerProfile> = None;
                    let mut idle_tick_req = false;
                    let mut ev_net = false;
                    let mut ev_bt = false;
                    let mut ev_media = false;
                    let mut ev_audio = false;
                    let mut ev_power = false;

                    let mut handle = |c: SysCmd| match c {
                        SysCmd::Refresh => want_full_refresh = true,
                        SysCmd::IdleTick => idle_tick_req = true,
                        SysCmd::Event(ev) => match ev {
                            SysEvent::Net => ev_net = true,
                            SysEvent::Bluetooth => ev_bt = true,
                            SysEvent::Media => ev_media = true,
                            SysEvent::Audio => ev_audio = true,
                            SysEvent::Power => ev_power = true,
                        },
                        SysCmd::SetVolume(v) => pending_vol = Some(v),
                        SysCmd::ToggleMute => toggle_mute = !toggle_mute,
                        SysCmd::ToggleMicMute => toggle_mic = !toggle_mic,
                        SysCmd::MediaControl(act) => media_ctrl = Some(act),
                        SysCmd::ToggleWifi(cur) => toggle_wifi_arg = Some(cur),
                        SysCmd::SetBrightness(b) => pending_bright = Some(b),
                        SysCmd::ToggleBluetooth(cur) => toggle_bt_arg = Some(cur),
                        SysCmd::RefreshNetwork { rescan } => {
                            want_net_refresh = Some(want_net_refresh.unwrap_or(false) || rescan);
                        }
                        SysCmd::ConnectWifi { ssid, password } => {
                            net_connect = Some((ssid, password));
                        }
                        SysCmd::DisconnectNetDevice(dev) => {
                            net_disconnect = Some(dev);
                        }
                        SysCmd::ToggleVpn { uuid, active } => {
                            vpn_toggle = Some((uuid, active));
                        }
                        SysCmd::RefreshBluetooth { scan } => {
                            want_bt_refresh = Some(want_bt_refresh.unwrap_or(false) || scan);
                        }
                        SysCmd::ConnectBt(mac) => bt_connect = Some(mac),
                        SysCmd::DisconnectBt(mac) => bt_disconnect = Some(mac),
                        SysCmd::PairBt(mac) => bt_pair = Some(mac),
                        SysCmd::RefreshAudio => want_audio_snap = true,
                        SysCmd::SetDefaultSink(name) => set_sink = Some(name),
                        SysCmd::SetDefaultSource(name) => set_source = Some(name),
                        SysCmd::SetPowerProfile(p) => set_power_prof = Some(p),
                    };

                    if let Some(c) = first {
                        handle(c);
                    }
                    while let Ok(c) = cmd_rx.try_recv() {
                        handle(c);
                    }

                    if let Some(pct) = pending_vol {
                        set_audio_volume_blocking(pct);
                        want_audio_refresh = true;
                    }
                    if let Some(pct) = pending_bright {
                        set_brightness_blocking(pct);
                        want_bright_refresh = true;
                    }
                    if toggle_mute {
                        toggle_audio_mute_blocking();
                        want_audio_refresh = true;
                    }
                    if toggle_mic {
                        toggle_mic_mute_blocking();
                    }
                    if let Some(act) = media_ctrl {
                        let _ = run_cmd_status_timeout("playerctl", &[act], Duration::from_millis(900));
                        thread::sleep(Duration::from_millis(120));
                        want_media_refresh = true;
                    }
                    if let Some(cur) = toggle_wifi_arg {
                        toggle_wifi_blocking(cur);
                        thread::sleep(Duration::from_millis(350));
                        want_full_refresh = true;
                    }
                    if let Some(cur) = toggle_bt_arg {
                        toggle_bluetooth_blocking(cur);
                        // Intel AX/AC Wi-Fi/BT combos (e.g. ThinkPad T590 AC-9560) need ~650ms to power up
                        thread::sleep(Duration::from_millis(650));
                        want_full_refresh = true;
                    }

                    let mut net_msg: Option<(bool, String)> = None;
                    if let Some((ssid, password)) = net_connect {
                        match network::connect_wifi(&ssid, password.as_deref()) {
                            Ok(m) => net_msg = Some((true, m)),
                            Err(e) => net_msg = Some((false, e)),
                        }
                        want_net_refresh = Some(false);
                        want_full_refresh = true;
                    }
                    if let Some(dev) = net_disconnect {
                        match network::disconnect_device(&dev) {
                            Ok(m) => net_msg = Some((true, m)),
                            Err(e) => net_msg = Some((false, e)),
                        }
                        want_net_refresh = Some(false);
                        want_full_refresh = true;
                    }
                    if let Some((uuid, active)) = vpn_toggle {
                        let res = if active {
                            network::deactivate_connection(&uuid)
                        } else {
                            network::activate_connection(&uuid)
                        };
                        match res {
                            Ok(m) => net_msg = Some((true, m)),
                            Err(e) => net_msg = Some((false, e)),
                        }
                        want_net_refresh = Some(false);
                        want_full_refresh = true;
                    }
                    if let Some(rescan) = want_net_refresh {
                        let snapshot = network::query_network_snapshot(rescan);
                        let _ = net_tx.send(NetUpdate {
                            snapshot,
                            message: net_msg.take(),
                        });
                        crate::wake::notify();
                    }

                    let mut bt_msg: Option<(bool, String)> = None;
                    if let Some(mac) = bt_connect {
                        match bluetooth::connect_device(&mac) {
                            Ok(m) => bt_msg = Some((true, m)),
                            Err(e) => bt_msg = Some((false, e)),
                        }
                        want_bt_refresh = Some(false);
                        want_full_refresh = true;
                    }
                    if let Some(mac) = bt_disconnect {
                        match bluetooth::disconnect_device(&mac) {
                            Ok(m) => bt_msg = Some((true, m)),
                            Err(e) => bt_msg = Some((false, e)),
                        }
                        want_bt_refresh = Some(false);
                        want_full_refresh = true;
                    }
                    if let Some(mac) = bt_pair {
                        match bluetooth::pair_and_connect(&mac) {
                            Ok(m) => bt_msg = Some((true, m)),
                            Err(e) => bt_msg = Some((false, e)),
                        }
                        want_bt_refresh = Some(false);
                        want_full_refresh = true;
                    }
                    if let Some(scan) = want_bt_refresh {
                        let snapshot = if scan {
                            bluetooth::scan_for_devices(4)
                        } else {
                            bluetooth::query_bluetooth_snapshot()
                        };
                        let _ = bt_tx.send(BtUpdate {
                            snapshot,
                            message: bt_msg.take(),
                        });
                        crate::wake::notify();
                    }

                    if let Some(sink) = set_sink {
                        let _ = audio::set_default_sink(&sink);
                        want_audio_snap = true;
                        want_audio_refresh = true;
                    }
                    if let Some(src) = set_source {
                        let _ = audio::set_default_source(&src);
                        want_audio_snap = true;
                    }
                    if want_audio_snap {
                        let _ = audio_tx.send(audio::query_audio_snapshot());
                        crate::wake::notify();
                    }
                    if let Some(p) = set_power_prof {
                        let _ = power::set_power_profile(p);
                        want_full_refresh = true;
                    }

                    if want_full_refresh {
                        last_bt = read_bluetooth_status();
                        last_status = query_system_status_with_bt(last_bt.clone());
                        if status_tx.send(last_status.clone()).is_err() {
                            break;
                        }
                        crate::wake::notify();
                        continue;
                    }

                    if idle_tick_req || ev_net || ev_bt || ev_media || ev_audio || ev_power {
                        let before = last_status.clone();
                        if idle_tick_req {
                            idle_tick = idle_tick.wrapping_add(1);
                            // Cheap sysfs reads only.
                            last_status.battery = read_battery_status();
                            last_status.brightness_pct = read_backlight_pct();
                            // Poll (with subprocesses) only what has no live event source.
                            ev_net |= !coverage.net.load(Ordering::Relaxed);
                            ev_media |= !coverage.media.load(Ordering::Relaxed);
                            ev_audio |= !coverage.audio.load(Ordering::Relaxed);
                            ev_power |= !coverage.power.load(Ordering::Relaxed);
                            // BT polling stays at every 3rd tick (~30s) when unsubscribed.
                            ev_bt |= !coverage.bluetooth.load(Ordering::Relaxed)
                                && idle_tick.is_multiple_of(3);
                        }
                        if ev_audio {
                            if let Some((vol, muted)) = read_audio_wpctl().or_else(read_audio_pactl) {
                                last_status.volume_pct = vol;
                                last_status.muted = muted;
                                last_status.audio_available = true;
                            }
                        }
                        if ev_net {
                            if let Some((kind, label, wifi_on)) =
                                read_network_nmcli().or_else(read_network_sysfs)
                            {
                                last_status.net_kind = kind;
                                last_status.net_label = label;
                                last_status.wifi_enabled = wifi_on;
                            }
                        }
                        if ev_bt {
                            last_bt = read_bluetooth_status();
                            last_status.bluetooth = last_bt.clone();
                        }
                        if ev_media {
                            last_status.media = read_mpris_media();
                        }
                        if ev_power {
                            last_status.power_profile = read_power_profile();
                        }
                        // Only wake the UI when something visible actually changed.
                        if last_status != before {
                            if status_tx.send(last_status.clone()).is_err() {
                                break;
                            }
                            crate::wake::notify();
                        }
                    }

                    if want_audio_refresh || want_bright_refresh || want_media_refresh {
                        // Fast targeted update: NEVER run nmcli/bluetoothctl during volume/brightness/media interactions!
                        if want_audio_refresh {
                            if let Some((vol, muted)) = read_audio_wpctl().or_else(read_audio_pactl) {
                                last_status.volume_pct = vol;
                                last_status.muted = muted;
                                last_status.audio_available = true;
                            }
                        }
                        if want_bright_refresh {
                            last_status.brightness_pct = read_backlight_pct();
                        }
                        if want_media_refresh {
                            last_status.media = read_mpris_media();
                        }
                        if status_tx.send(last_status.clone()).is_err() {
                            break;
                        }
                        crate::wake::notify();
                    }
                }
            });

        Self {
            cmd_tx,
            status_rx,
            net_rx,
            bt_rx,
            audio_rx,
        }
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

    pub fn toggle_mic_mute(&self) {
        let _ = self.cmd_tx.send(SysCmd::ToggleMicMute);
    }

    pub fn media_control(&self, action: &'static str) {
        let _ = self.cmd_tx.send(SysCmd::MediaControl(action));
    }

    pub fn toggle_wifi(&self, currently_enabled: bool) {
        let _ = self.cmd_tx.send(SysCmd::ToggleWifi(currently_enabled));
    }

    pub fn set_brightness(&self, pct: u8) {
        let _ = self.cmd_tx.send(SysCmd::SetBrightness(pct.clamp(2, 100)));
    }

    pub fn toggle_bluetooth(&self, currently_powered: bool) {
        let _ = self.cmd_tx.send(SysCmd::ToggleBluetooth(currently_powered));
    }

    pub fn refresh_network(&self, rescan: bool) {
        let _ = self.cmd_tx.send(SysCmd::RefreshNetwork { rescan });
    }

    pub fn connect_wifi(&self, ssid: String, password: Option<String>) {
        let _ = self.cmd_tx.send(SysCmd::ConnectWifi { ssid, password });
    }

    pub fn disconnect_net_device(&self, device: String) {
        let _ = self.cmd_tx.send(SysCmd::DisconnectNetDevice(device));
    }

    pub fn toggle_vpn(&self, uuid: String, currently_active: bool) {
        let _ = self.cmd_tx.send(SysCmd::ToggleVpn {
            uuid,
            active: currently_active,
        });
    }

    pub fn refresh_bluetooth(&self, scan: bool) {
        let _ = self.cmd_tx.send(SysCmd::RefreshBluetooth { scan });
    }

    pub fn connect_bt(&self, mac: String) {
        let _ = self.cmd_tx.send(SysCmd::ConnectBt(mac));
    }

    pub fn disconnect_bt(&self, mac: String) {
        let _ = self.cmd_tx.send(SysCmd::DisconnectBt(mac));
    }

    pub fn pair_bt(&self, mac: String) {
        let _ = self.cmd_tx.send(SysCmd::PairBt(mac));
    }

    pub fn refresh_audio_devices(&self) {
        let _ = self.cmd_tx.send(SysCmd::RefreshAudio);
    }

    pub fn set_default_sink(&self, name: String) {
        let _ = self.cmd_tx.send(SysCmd::SetDefaultSink(name));
    }

    pub fn set_default_source(&self, name: String) {
        let _ = self.cmd_tx.send(SysCmd::SetDefaultSource(name));
    }

    pub fn set_power_profile(&self, profile: PowerProfile) {
        let _ = self.cmd_tx.send(SysCmd::SetPowerProfile(profile));
    }

    pub fn poll_latest(&self) -> Option<SystemStatus> {
        let mut latest = None;
        while let Ok(st) = self.status_rx.try_recv() {
            latest = Some(st);
        }
        latest
    }

    pub fn poll_net_update(&self) -> Option<NetUpdate> {
        let mut latest = None;
        while let Ok(u) = self.net_rx.try_recv() {
            latest = Some(u);
        }
        latest
    }

    pub fn poll_bt_update(&self) -> Option<BtUpdate> {
        let mut latest = None;
        while let Ok(u) = self.bt_rx.try_recv() {
            latest = Some(u);
        }
        latest
    }

    pub fn poll_audio_snapshot(&self) -> Option<AudioSnapshot> {
        let mut latest = None;
        while let Ok(a) = self.audio_rx.try_recv() {
            latest = Some(a);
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
    st.media = read_mpris_media();
    st.power_profile = read_power_profile();
    st
}

fn read_power_profile() -> Option<PowerProfile> {
    if let Some(p) = sys_events::read_power_profile_dbus() {
        return PowerProfile::from_str_opt(&p);
    }
    let out = run_cmd_output_timeout("powerprofilesctl", &["get"], Duration::from_millis(450))?;
    if !out.status.success() {
        return None;
    }
    PowerProfile::from_str_opt(&String::from_utf8_lossy(&out.stdout))
}

fn parse_playerctl_metadata(raw: &str) -> Option<MediaStatus> {
    let line = raw.lines().find(|l| !l.trim().is_empty())?;
    let mut parts = line.splitn(4, '\t');
    let status = parts.next()?.trim();
    let playing = match status {
        "Playing" => true,
        "Paused" => false,
        _ => return None,
    };
    let player = parts.next().unwrap_or("").trim().to_string();
    let artist = parts.next().unwrap_or("").trim().to_string();
    let mut title = parts.next().unwrap_or("").trim().to_string();
    if title.is_empty() {
        if player.is_empty() {
            return None;
        }
        title = player.clone();
    }
    Some(MediaStatus {
        playing,
        title,
        artist,
        player,
    })
}

fn read_mpris_media() -> Option<MediaStatus> {
    let out = run_cmd_output_timeout(
        "playerctl",
        &[
            "metadata",
            "--format",
            "{{status}}\t{{playerName}}\t{{artist}}\t{{title}}",
        ],
        Duration::from_millis(450),
    )?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    parse_playerctl_metadata(&s)
}

#[allow(dead_code)]
pub fn query_system_status() -> SystemStatus {
    query_system_status_with_bt(read_bluetooth_status())
}

fn read_audio_wpctl() -> Option<(u8, bool)> {
    let out = run_cmd_output_timeout(
        "wpctl",
        &["get-volume", "@DEFAULT_AUDIO_SINK@"],
        Duration::from_millis(900),
    )?;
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
    let vol_out = run_cmd_output_timeout(
        "pactl",
        &["get-sink-volume", "@DEFAULT_SINK@"],
        Duration::from_millis(900),
    )?;
    if !vol_out.status.success() {
        return None;
    }
    let vol_s = String::from_utf8_lossy(&vol_out.stdout);
    let pct = parse_pactl_volume(&vol_s)?;

    let muted = run_cmd_output_timeout(
        "pactl",
        &["get-sink-mute", "@DEFAULT_SINK@"],
        Duration::from_millis(900),
    )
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
    let t = Duration::from_millis(900);
    if run_cmd_status_timeout("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &wp_arg], t) {
        let _ = run_cmd_status_timeout("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "0"], t);
        return;
    }
    let pct_arg = format!("{clamped}%");
    let _ = run_cmd_status_timeout("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &pct_arg], t);
    let _ = run_cmd_status_timeout("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "0"], t);
}

fn toggle_audio_mute_blocking() {
    let t = Duration::from_millis(900);
    if run_cmd_status_timeout("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"], t) {
        return;
    }
    let _ = run_cmd_status_timeout("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "toggle"], t);
}

fn toggle_mic_mute_blocking() {
    let t = Duration::from_millis(900);
    if run_cmd_status_timeout("wpctl", &["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"], t) {
        return;
    }
    let _ = run_cmd_status_timeout("pactl", &["set-source-mute", "@DEFAULT_SOURCE@", "toggle"], t);
}

fn read_network_nmcli() -> Option<(NetKind, String, bool)> {
    let t = Duration::from_millis(1200);
    let wifi_on = run_cmd_output_timeout("nmcli", &["radio", "wifi"], t)
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("enabled"))
        .unwrap_or(false);

    let out = run_cmd_output_timeout("nmcli", &["-t", "-f", "TYPE,STATE,CONNECTION", "device"], t)?;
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
        let conn = parts.next().unwrap_or("").trim().replace("\\:", ":");
        if state != "connected" && !state.starts_with("connected ") {
            continue;
        }
        match dev_type {
            "wifi" => {
                wifi_match = Some(if conn.is_empty() {
                    "Wi-Fi".to_string()
                } else {
                    conn
                });
            }
            "ethernet" => {
                eth_match = Some(if conn.is_empty() {
                    "Ethernet".to_string()
                } else {
                    conn
                });
            }
            _ => {}
        }
    }

    // Prefer wired Ethernet over Wi-Fi when docked (e.g. ThinkPad USB-C dock)
    if let Some(label) = eth_match {
        Some((NetKind::Ethernet, label, wifi_on))
    } else if let Some(label) = wifi_match {
        Some((NetKind::Wifi, label, wifi_on))
    } else {
        Some((NetKind::Offline, "Offline".to_string(), wifi_on))
    }
}

fn read_network_sysfs() -> Option<(NetKind, String, bool)> {
    let entries = fs::read_dir("/sys/class/net").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "lo"
            || name.starts_with("docker")
            || name.starts_with("veth")
            || name.starts_with("virbr")
            || name.starts_with("br-")
            || name.starts_with("wg")
            || name.starts_with("tailscale")
            || name.starts_with("tun")
            || name.starts_with("podman")
        {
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
    let _ = run_cmd_status_timeout("nmcli", &["radio", "wifi", target], Duration::from_millis(1500));
}

fn read_backlight_pct() -> Option<u8> {
    let mut dirs: Vec<(u8, std::path::PathBuf)> = fs::read_dir("/sys/class/backlight")
        .ok()?
        .flatten()
        .map(|e| {
            let p = e.path();
            let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
            // Prefer raw hardware backlight (matches brightnessctl's default on hybrid laptops)
            let prio = match kind.trim() {
                "raw" => 0,
                "platform" => 1,
                _ => 2,
            };
            (prio, p)
        })
        .collect();
    dirs.sort_by_key(|(prio, _)| *prio);
    for (_, path) in dirs {
        let Some(cur) = fs::read_to_string(path.join("brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
        else {
            continue;
        };
        let Some(max) = fs::read_to_string(path.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
        else {
            continue;
        };
        if let Some(pct) = (cur * 100 + max / 2).checked_div(max) {
            return Some(pct.min(100) as u8);
        }
    }
    None
}

fn set_brightness_blocking(pct: u8) {
    let clamped = pct.clamp(2, 100);
    let arg = format!("{clamped}%");
    if run_cmd_status_timeout(
        "brightnessctl",
        &["-c", "backlight", "set", &arg],
        Duration::from_millis(900),
    ) {
        return;
    }
    if let Ok(entries) = fs::read_dir("/sys/class/backlight") {
        let mut dirs: Vec<(u8, std::path::PathBuf)> = entries
            .flatten()
            .map(|e| {
                let p = e.path();
                let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
                let prio = match kind.trim() {
                    "raw" => 0,
                    "platform" => 1,
                    _ => 2,
                };
                (prio, p)
            })
            .collect();
        dirs.sort_by_key(|(prio, _)| *prio);
        for (_, path) in dirs {
            let max: u64 = match fs::read_to_string(path.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                Some(v) if v > 0 => v,
                _ => continue,
            };
            let target = ((max * clamped as u64 + 50) / 100).max(1).min(max);
            if fs::write(path.join("brightness"), target.to_string()).is_ok() {
                return;
            }
        }
    }
}

/// Spawns a background systemd-logind `PrepareForSleep` watcher holding a `delay` sleep
/// inhibitor so closing a laptop lid or running `systemctl suspend` ALWAYS locks the
/// session with `vexel-lock` BEFORE the kernel freezes.
pub fn spawn_sleep_lock_watcher() {
    let _ = thread::Builder::new()
        .name("vexel-sleep-lock".into())
        .spawn(|| {
            let Ok(conn) = zbus::blocking::Connection::system() else {
                return;
            };
            let Ok(proxy) = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            ) else {
                return;
            };
            let acquire_delay_lock = |p: &zbus::blocking::Proxy<'_>| -> Option<zbus::zvariant::OwnedFd> {
                p.call::<_, _, zbus::zvariant::OwnedFd>(
                    "Inhibit",
                    &("sleep", "VEXEL DE", "Lock screen before system suspend", "delay"),
                )
                .ok()
            };
            let mut lock_fd = acquire_delay_lock(&proxy);
            let Ok(mut signals) = proxy.receive_signal("PrepareForSleep") else {
                return;
            };
            for sig in &mut signals {
                let going_to_sleep: bool = sig.body().deserialize().unwrap_or(false);
                if going_to_sleep {
                    crate::ipc_client::spawn("vexel-lock");
                    // Give vexel-lock time to acquire ext-session-lock-v1 and render before kernel suspend
                    thread::sleep(Duration::from_millis(650));
                    // Dropping the delay FD tells logind it may now proceed with suspend
                    drop(lock_fd.take());
                } else {
                    // Resumed: the main loop may be sleeping towards a pre-suspend deadline
                    // (monotonic clocks stop while suspended) — wake it to refresh the clock.
                    crate::wake::notify();
                    if lock_fd.is_none() {
                        // Re-acquire delay inhibitor for the next suspend cycle
                        lock_fd = acquire_delay_lock(&proxy);
                    }
                }
            }
        });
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
        .all(|(_, _, s)| s.eq_ignore_ascii_case("Full") || s.eq_ignore_ascii_case("Not charging"));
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
        if let Ok(present) = fs::read_to_string(path.join("present")) {
            if present.trim() == "0" {
                continue;
            }
        }
        if let Ok(scope) = fs::read_to_string(path.join("scope")) {
            if scope.trim().eq_ignore_ascii_case("Device") {
                continue;
            }
        }
        let weight = fs::read_to_string(path.join("energy_full"))
            .or_else(|_| fs::read_to_string(path.join("charge_full")))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let cap_opt = fs::read_to_string(path.join("capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .or_else(|| {
                if weight == 0 {
                    return None;
                }
                let now = fs::read_to_string(path.join("energy_now"))
                    .or_else(|_| fs::read_to_string(path.join("charge_now")))
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())?;
                Some(((now * 100 + weight / 2) / weight).min(100) as u8)
            });
        let Some(cap) = cap_opt else {
            continue;
        };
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
    let t = Duration::from_millis(1200);
    let powered = run_cmd_output_timeout("bluetoothctl", &["show"], t)
        .filter(|o| o.status.success())
        .map(|o| parse_bluetoothctl_powered(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false);
    let connected_name = if powered {
        run_cmd_output_timeout("bluetoothctl", &["devices", "Connected"], t)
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
    let _ = run_cmd_status_timeout("bluetoothctl", &["power", target], Duration::from_millis(1500));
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

    #[test]
    fn parses_playerctl_mpris_metadata() {
        let playing = parse_playerctl_metadata("Playing\tspotify\tDaft Punk\tVeridis Quo\n").unwrap();
        assert!(playing.playing);
        assert_eq!(playing.player, "spotify");
        assert_eq!(playing.artist, "Daft Punk");
        assert_eq!(playing.title, "Veridis Quo");

        let paused = parse_playerctl_metadata("Paused\tfirefox\t\tLofi Hip Hop\n").unwrap();
        assert!(!paused.playing);
        assert_eq!(paused.artist, "");
        assert_eq!(paused.title, "Lofi Hip Hop");

        assert_eq!(parse_playerctl_metadata("Stopped\tspotify\t\t\n"), None);
    }
}
