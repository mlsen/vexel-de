use std::cell::Cell;
use std::fs;
use std::process::Output;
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
/// daemon can never hang `SystemWorker` (shared poll()/pidfd based runner, no helper threads).
fn run_cmd_output_timeout(prog: &str, args: &[&str], timeout: Duration) -> Option<Output> {
    vexel_protocol::sys::run_cmd_timeout(prog, args, timeout)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BatteryWarning {
    Low,
    Critical,
}

impl BatteryWarning {
    fn for_percent(percent: u8) -> Option<Self> {
        match percent {
            0..=5 => Some(Self::Critical),
            6..=15 => Some(Self::Low),
            _ => None,
        }
    }
}

/// Remembers which warnings were given since the battery was last charged.
#[derive(Debug, Default)]
pub struct BatteryWatch {
    warned: Option<BatteryWarning>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryNews {
    /// Tell the user now; each warning comes once per discharge.
    Warn(BatteryWarning),
    /// The charger is in: the warning is settled.
    Settled,
}

impl BatteryWatch {
    pub fn update(&mut self, battery: Option<&BatteryStatus>) -> Option<BatteryNews> {
        // No reading says nothing about the charger.
        let battery = battery?;
        if battery.charging || battery.full {
            return self.warned.take().map(|_| BatteryNews::Settled);
        }
        let due = BatteryWarning::for_percent(battery.percent)?;
        if self.warned >= Some(due) {
            return None;
        }
        self.warned = Some(due);
        Some(BatteryNews::Warn(due))
    }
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
    /// The Wi-Fi network that could not be connected to.
    pub wifi_failed: Option<String>,
    /// This VPN needs a login, which is typed into VEXEL Settings.
    pub vpn_login: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BtUpdate {
    pub snapshot: BluetoothSnapshot,
    pub message: Option<(bool, String)>,
}

/// Commands for the quick worker: nothing here takes longer than a moment.
#[derive(Debug, PartialEq, Eq)]
enum SysCmd {
    Refresh,
    /// A D-Bus / `pactl subscribe` change notification.
    Event(SysEvent),
    SetVolume(u8),
    ToggleMute,
    /// `announce`: the key was pressed, which has to show the result.
    ToggleMicMute {
        announce: bool,
    },
    MediaControl(&'static str),
    SetBrightness(u8),
    RefreshAudio,
    SetDefaultSink(String),
    SetDefaultSource(String),
    SetPowerProfile(PowerProfile),
    /// The user switched Wi-Fi or Bluetooth on or off; shown until the result is in.
    WifiSwitched(bool),
    BluetoothSwitched(bool),
    /// What the network and Bluetooth workers read.
    Network(NetStatus),
    Bluetooth(BluetoothStatus),
}

/// `nmcli` commands: connecting can take many seconds.
#[derive(Debug, PartialEq, Eq)]
enum NetCmd {
    Status,
    Toggle(bool),
    Refresh {
        rescan: bool,
    },
    ConnectWifi {
        ssid: String,
        password: Option<String>,
    },
    DisconnectDevice(String),
    ToggleVpn {
        uuid: String,
        active: bool,
    },
}

/// `bluetoothctl` commands: searching and pairing can take many seconds.
#[derive(Debug, PartialEq, Eq)]
enum BtCmd {
    Status,
    Toggle(bool),
    Refresh { scan: bool },
    Connect(String),
    Disconnect(String),
    Pair(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NetStatus {
    kind: NetKind,
    label: String,
    wifi_enabled: bool,
}

/// The command queues, one per worker.
#[derive(Clone)]
struct Queues {
    sys: Sender<SysCmd>,
    net: Sender<NetCmd>,
    bt: Sender<BtCmd>,
}

impl Queues {
    fn event(&self, ev: SysEvent) {
        match ev {
            SysEvent::Net => {
                let _ = self.net.send(NetCmd::Status);
            }
            SysEvent::Bluetooth => {
                let _ = self.bt.send(BtCmd::Status);
            }
            _ => {
                let _ = self.sys.send(SysCmd::Event(ev));
            }
        }
    }
}

/// Non-blocking background workers so `wpctl` / `pactl` / `nmcli` subprocesses NEVER stall
/// the Wayland shell UI thread (keeps slider drag and taskbar clicks silky smooth!).
///
/// Network and Bluetooth have a thread each: joining a Wi-Fi or searching for devices takes
/// seconds, and volume, brightness and media keys must not wait for that.
pub struct SystemWorker {
    queues: Queues,
    status_rx: Receiver<(SystemStatus, Changes)>,
    net_rx: Receiver<NetUpdate>,
    bt_rx: Receiver<BtUpdate>,
    audio_rx: Receiver<AudioSnapshot>,
    mic_rx: Receiver<Option<bool>>,
    /// What the user changed here so far.
    sent: Cell<Changes>,
}

/// Counts the user's changes to what the shell shows right away. A status that was read
/// before the latest of them holds an older value.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Changes {
    audio: u64,
    brightness: u64,
}

impl Changes {
    fn count(&mut self, cmd: &SysCmd) {
        match cmd {
            SysCmd::SetVolume(_) | SysCmd::ToggleMute => self.audio += 1,
            SysCmd::SetBrightness(_) => self.brightness += 1,
            _ => {}
        }
    }
}

impl SystemWorker {
    pub fn spawn() -> Self {
        let (sys_tx, sys_cmds) = mpsc::channel::<SysCmd>();
        let (net_cmd_tx, net_cmds) = mpsc::channel::<NetCmd>();
        let (bt_cmd_tx, bt_cmds) = mpsc::channel::<BtCmd>();
        let (status_tx, status_rx) = mpsc::channel::<(SystemStatus, Changes)>();
        let (net_tx, net_rx) = mpsc::channel::<NetUpdate>();
        let (bt_tx, bt_rx) = mpsc::channel::<BtUpdate>();
        let (audio_tx, audio_rx) = mpsc::channel::<AudioSnapshot>();
        let (mic_tx, mic_rx) = mpsc::channel::<Option<bool>>();
        let queues = Queues {
            sys: sys_tx,
            net: net_cmd_tx,
            bt: bt_cmd_tx,
        };

        // Change notifications replace periodic nmcli/wpctl/playerctl/bluetoothctl/
        // powerprofilesctl spawns; sources that cannot be subscribed keep being polled.
        let coverage: Arc<EventCoverage> = {
            let queues = queues.clone();
            sys_events::spawn_watchers(move |ev| queues.event(ev))
        };

        let _ = thread::Builder::new()
            .name("vexel-sys-worker".into())
            .spawn({
                let coverage = Arc::clone(&coverage);
                move || run_sys_worker(sys_cmds, &coverage, &status_tx, &audio_tx, &mic_tx)
            });
        let _ = thread::Builder::new()
            .name("vexel-net-worker".into())
            .spawn({
                let coverage = Arc::clone(&coverage);
                let sys = queues.sys.clone();
                move || run_net_worker(net_cmds, &coverage, &sys, &net_tx)
            });
        let _ = thread::Builder::new()
            .name("vexel-bt-worker".into())
            .spawn({
                let sys = queues.sys.clone();
                move || run_bt_worker(bt_cmds, &coverage, &sys, &bt_tx)
            });

        Self {
            queues,
            status_rx,
            net_rx,
            bt_rx,
            audio_rx,
            mic_rx,
            sent: Cell::default(),
        }
    }

    fn change(&self, cmd: SysCmd) {
        let mut sent = self.sent.get();
        sent.count(&cmd);
        self.sent.set(sent);
        let _ = self.queues.sys.send(cmd);
    }

    pub fn request_refresh(&self) {
        let _ = self.queues.sys.send(SysCmd::Refresh);
        let _ = self.queues.net.send(NetCmd::Status);
        let _ = self.queues.bt.send(BtCmd::Status);
    }

    pub fn set_volume(&self, pct: u8) {
        self.change(SysCmd::SetVolume(pct.min(100)));
    }

    pub fn toggle_mute(&self) {
        self.change(SysCmd::ToggleMute);
    }

    /// `announce` sends the result to [`Self::poll_mic_muted`].
    pub fn toggle_mic_mute(&self, announce: bool) {
        let _ = self.queues.sys.send(SysCmd::ToggleMicMute { announce });
    }

    pub fn media_control(&self, action: &'static str) {
        let _ = self.queues.sys.send(SysCmd::MediaControl(action));
    }

    pub fn toggle_wifi(&self, currently_enabled: bool) {
        let _ = self
            .queues
            .sys
            .send(SysCmd::WifiSwitched(!currently_enabled));
        let _ = self.queues.net.send(NetCmd::Toggle(currently_enabled));
    }

    pub fn set_brightness(&self, pct: u8) {
        self.change(SysCmd::SetBrightness(pct.clamp(2, 100)));
    }

    pub fn toggle_bluetooth(&self, currently_powered: bool) {
        let _ = self
            .queues
            .sys
            .send(SysCmd::BluetoothSwitched(!currently_powered));
        let _ = self.queues.bt.send(BtCmd::Toggle(currently_powered));
    }

    pub fn refresh_network(&self, rescan: bool) {
        let _ = self.queues.net.send(NetCmd::Refresh { rescan });
    }

    pub fn connect_wifi(&self, ssid: String, password: Option<String>) {
        let _ = self.queues.net.send(NetCmd::ConnectWifi { ssid, password });
    }

    pub fn disconnect_net_device(&self, device: String) {
        let _ = self.queues.net.send(NetCmd::DisconnectDevice(device));
    }

    pub fn toggle_vpn(&self, uuid: String, currently_active: bool) {
        let _ = self.queues.net.send(NetCmd::ToggleVpn {
            uuid,
            active: currently_active,
        });
    }

    pub fn refresh_bluetooth(&self, scan: bool) {
        let _ = self.queues.bt.send(BtCmd::Refresh { scan });
    }

    pub fn connect_bt(&self, mac: String) {
        let _ = self.queues.bt.send(BtCmd::Connect(mac));
    }

    pub fn disconnect_bt(&self, mac: String) {
        let _ = self.queues.bt.send(BtCmd::Disconnect(mac));
    }

    pub fn pair_bt(&self, mac: String) {
        let _ = self.queues.bt.send(BtCmd::Pair(mac));
    }

    pub fn refresh_audio_devices(&self) {
        let _ = self.queues.sys.send(SysCmd::RefreshAudio);
    }

    pub fn set_default_sink(&self, name: String) {
        let _ = self.queues.sys.send(SysCmd::SetDefaultSink(name));
    }

    pub fn set_default_source(&self, name: String) {
        let _ = self.queues.sys.send(SysCmd::SetDefaultSource(name));
    }

    pub fn set_power_profile(&self, profile: PowerProfile) {
        let _ = self.queues.sys.send(SysCmd::SetPowerProfile(profile));
    }

    /// The latest status. Volume and brightness stay as in `shown` while a change the user
    /// made is still on its way: what was read before it must not take a step back.
    pub fn poll_latest(&self, shown: &SystemStatus) -> Option<SystemStatus> {
        let (mut status, seen) = self.status_rx.try_iter().last()?;
        let sent = self.sent.get();
        if seen.audio < sent.audio {
            status.volume_pct = shown.volume_pct;
            status.muted = shown.muted;
        }
        if seen.brightness < sent.brightness {
            status.brightness_pct = shown.brightness_pct;
        }
        Some(status)
    }

    /// Whether the microphone is muted now, after its key was pressed. The inner `None`:
    /// there is no microphone.
    pub fn poll_mic_muted(&self) -> Option<Option<bool>> {
        self.mic_rx.try_iter().last()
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

/// Waits for the next command, at most `wait` (then the batch is empty). What else is queued
/// comes along, so that a burst (slider dragging) ends in one action. `None`: shell is gone.
fn next_batch<T>(commands: &Receiver<T>, wait: Duration) -> Option<Vec<T>> {
    let mut batch = match commands.recv_timeout(wait) {
        Ok(cmd) => vec![cmd],
        Err(mpsc::RecvTimeoutError::Timeout) => Vec::new(),
        Err(mpsc::RecvTimeoutError::Disconnected) => return None,
    };
    batch.extend(commands.try_iter());
    Some(batch)
}

/// How often a source without change notifications is asked.
const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Safety-net interval while change notifications are live.
const IDLE_INTERVAL: Duration = Duration::from_secs(60);

fn poll_interval(covered: bool) -> Duration {
    if covered {
        IDLE_INTERVAL
    } else {
        POLL_INTERVAL
    }
}

fn read_network() -> Option<NetStatus> {
    let (kind, label, wifi_enabled) = read_network_nmcli().or_else(read_network_sysfs)?;
    Some(NetStatus {
        kind,
        label,
        wifi_enabled,
    })
}

/// What the quick worker reads again.
#[derive(Default, Clone, Copy)]
struct Reads {
    audio: bool,
    brightness: bool,
    battery: bool,
    media: bool,
    power: bool,
}

impl Reads {
    const ALL: Self = Self {
        audio: true,
        brightness: true,
        battery: true,
        media: true,
        power: true,
    };

    fn update(self, status: &mut SystemStatus) {
        if self.audio {
            if let Some((volume, muted)) = read_audio_wpctl().or_else(read_audio_pactl) {
                status.volume_pct = volume;
                status.muted = muted;
                status.audio_available = true;
            }
        }
        if self.brightness {
            status.brightness_pct = read_backlight_pct();
        }
        if self.battery {
            status.battery = read_battery_status();
        }
        if self.media {
            status.media = read_mpris_media();
        }
        if self.power {
            status.power_profile = read_power_profile();
        }
    }
}

/// What a batch of commands comes down to: of several values only the last one counts, of
/// key presses every single one.
#[derive(Default)]
struct Todo {
    reads: Reads,
    /// The panel shows the user's choice already: answer with what is really so, even if
    /// that is what it was before.
    answer: bool,
    volume: Option<u8>,
    brightness: Option<u8>,
    /// Set if the key was pressed; `false` if the presses cancel each other out.
    toggle_mute: Option<bool>,
    toggle_mic: Option<bool>,
    announce_mic: bool,
    media: Vec<&'static str>,
    audio_devices: bool,
    sink: Option<String>,
    source: Option<String>,
    profile: Option<PowerProfile>,
}

impl Todo {
    fn add(&mut self, cmd: SysCmd, status: &mut SystemStatus) {
        match cmd {
            SysCmd::Refresh => {
                self.reads = Reads::ALL;
                self.answer = true;
            }
            SysCmd::Event(ev) => match ev {
                SysEvent::Media => self.reads.media = true,
                SysEvent::Audio => self.reads.audio = true,
                SysEvent::Power => self.reads.power = true,
                SysEvent::Battery => self.reads.battery = true,
                SysEvent::Time => {
                    crate::time::mark_time_changed();
                    crate::wake::notify();
                }
                // Go to their own workers.
                SysEvent::Net | SysEvent::Bluetooth => {}
            },
            SysCmd::SetVolume(v) => {
                self.volume = Some(v);
                // Setting the volume turns the sound on, whatever the mute key did before.
                self.toggle_mute = None;
            }
            SysCmd::ToggleMute => self.toggle_mute = Some(!self.toggle_mute.unwrap_or(false)),
            SysCmd::ToggleMicMute { announce } => {
                self.toggle_mic = Some(!self.toggle_mic.unwrap_or(false));
                self.announce_mic |= announce;
            }
            SysCmd::MediaControl(act) => self.media.push(act),
            SysCmd::SetBrightness(b) => self.brightness = Some(b),
            SysCmd::RefreshAudio => self.audio_devices = true,
            SysCmd::SetDefaultSink(name) => self.sink = Some(name),
            SysCmd::SetDefaultSource(name) => self.source = Some(name),
            SysCmd::SetPowerProfile(p) => self.profile = Some(p),
            // The answer to the switch may come in the same batch and take it back.
            SysCmd::WifiSwitched(on) => {
                status.wifi_enabled = on;
                self.answer = true;
            }
            SysCmd::BluetoothSwitched(on) => {
                self.answer = true;
                status.bluetooth.powered = on;
                status.bluetooth.connected_name = None;
            }
            SysCmd::Network(net) => {
                status.net_kind = net.kind;
                status.net_label = net.label;
                status.wifi_enabled = net.wifi_enabled;
            }
            SysCmd::Bluetooth(bt) => status.bluetooth = bt,
        }
    }
}

/// Volume, brightness, media, power profile and battery, plus putting together what the
/// other workers report.
fn run_sys_worker(
    commands: Receiver<SysCmd>,
    coverage: &EventCoverage,
    status_tx: &Sender<(SystemStatus, Changes)>,
    audio_tx: &Sender<AudioSnapshot>,
    mic_tx: &Sender<Option<bool>>,
) {
    let mut status = SystemStatus::default();
    let mut seen = Changes::default();
    Reads::ALL.update(&mut status);
    if status_tx.send((status.clone(), seen)).is_err() {
        return;
    }
    crate::wake::notify();
    let mut last_tick = Instant::now();

    loop {
        let interval = poll_interval(coverage.quick());
        let wait = interval.saturating_sub(last_tick.elapsed());
        let Some(mut batch) = next_batch(&commands, wait) else {
            return;
        };
        // Signals tend to arrive in bursts (track change): give them a moment to coalesce
        // into one refresh.
        if matches!(batch.first(), Some(SysCmd::Event(_))) {
            thread::sleep(Duration::from_millis(150));
            batch.extend(commands.try_iter());
        }

        let before = status.clone();
        let mut todo = Todo::default();
        for cmd in batch {
            seen.count(&cmd);
            todo.add(cmd, &mut status);
        }
        let Todo {
            mut reads,
            mut answer,
            mut audio_devices,
            ..
        } = todo;

        if let Some(pct) = todo.volume {
            set_audio_volume_blocking(pct);
            reads.audio = true;
            answer = true;
        }
        if let Some(pct) = todo.brightness {
            set_brightness_blocking(pct);
            reads.brightness = true;
            answer = true;
        }
        if let Some(toggle) = todo.toggle_mute {
            if toggle {
                toggle_audio_mute_blocking();
            }
            reads.audio = true;
            answer = true;
        }
        if let Some(toggle) = todo.toggle_mic {
            if toggle {
                toggle_mic_mute_blocking();
            }
            if todo.announce_mic {
                let _ = mic_tx.send(read_mic_muted());
                crate::wake::notify();
            }
        }
        if !todo.media.is_empty() {
            for act in todo.media {
                let _ = run_cmd_status_timeout("playerctl", &[act], Duration::from_millis(900));
            }
            thread::sleep(Duration::from_millis(120));
            reads.media = true;
            answer = true;
        }
        if let Some(name) = todo.sink {
            let _ = audio::set_default_sink(&name);
            audio_devices = true;
            reads.audio = true;
            answer = true;
        }
        if let Some(name) = todo.source {
            let _ = audio::set_default_source(&name);
            audio_devices = true;
        }
        if audio_devices {
            let _ = audio_tx.send(audio::query_audio_snapshot());
            crate::wake::notify();
        }
        if let Some(p) = todo.profile {
            let _ = power::set_power_profile(p);
            reads.power = true;
            answer = true;
        }

        if last_tick.elapsed() >= interval {
            last_tick = Instant::now();
            // Cheap sysfs reads only.
            reads.battery = true;
            reads.brightness = true;
            // Poll (with subprocesses) only what has no live event source.
            reads.media |= !coverage.media.load(Ordering::Relaxed);
            reads.audio |= !coverage.audio.load(Ordering::Relaxed);
            reads.power |= !coverage.power.load(Ordering::Relaxed);
        }
        reads.update(&mut status);
        // Only wake the UI when something visible actually changed.
        if answer || status != before {
            if status_tx.send((status.clone(), seen)).is_err() {
                return;
            }
            crate::wake::notify();
        }
    }
}

fn outcome(result: Result<String, String>) -> Option<(bool, String)> {
    Some(match result {
        Ok(message) => (true, message),
        Err(message) => (false, message),
    })
}

/// Everything that talks to NetworkManager.
fn run_net_worker(
    commands: Receiver<NetCmd>,
    coverage: &EventCoverage,
    sys: &Sender<SysCmd>,
    updates: &Sender<NetUpdate>,
) {
    let report = || match read_network() {
        Some(net) => sys.send(SysCmd::Network(net)).is_ok(),
        None => true,
    };
    if !report() {
        return;
    }
    loop {
        let covered = coverage.net.load(Ordering::Relaxed);
        let Some(mut batch) = next_batch(&commands, poll_interval(covered)) else {
            return;
        };
        let mut status = batch.is_empty() && !covered;
        if batch == [NetCmd::Status] {
            // NetworkManager goes through several states in a row.
            thread::sleep(Duration::from_millis(150));
            batch.extend(commands.try_iter());
        }

        let mut toggle: Option<bool> = None;
        let mut refresh: Option<bool> = None;
        let mut connect: Option<(String, Option<String>)> = None;
        let mut disconnect: Option<String> = None;
        let mut vpn: Option<(String, bool)> = None;
        for cmd in batch {
            match cmd {
                NetCmd::Status => status = true,
                NetCmd::Toggle(cur) => toggle = Some(cur),
                NetCmd::Refresh { rescan } => refresh = Some(refresh.unwrap_or(false) || rescan),
                NetCmd::ConnectWifi { ssid, password } => connect = Some((ssid, password)),
                NetCmd::DisconnectDevice(dev) => disconnect = Some(dev),
                NetCmd::ToggleVpn { uuid, active } => vpn = Some((uuid, active)),
            }
        }

        if let Some(cur) = toggle {
            toggle_wifi_blocking(cur);
            thread::sleep(Duration::from_millis(350));
            status = true;
        }
        let mut message = None;
        let mut wifi_failed = None;
        if let Some((ssid, password)) = connect {
            let result = match password.as_deref() {
                // Also right for a network that is not saved yet.
                Some(pw) => network::connect_wifi_with_new_key(&ssid, pw),
                None => network::connect_wifi(&ssid, None),
            };
            wifi_failed = result.is_err().then_some(ssid);
            message = outcome(result);
        }
        if let Some(dev) = disconnect {
            message = outcome(network::disconnect_device(&dev));
        }
        let mut vpn_login = None;
        match vpn {
            Some((uuid, true)) => message = outcome(network::deactivate_connection(&uuid)),
            Some((uuid, false)) if network::vpn_needs_login(&uuid) => vpn_login = Some(uuid),
            Some((uuid, false)) => message = outcome(network::activate_connection(&uuid)),
            None => {}
        }
        if message.is_some() || vpn_login.is_some() {
            refresh = refresh.or(Some(false));
            status = true;
        }
        if let Some(rescan) = refresh {
            let snapshot = network::query_network_snapshot(rescan);
            let _ = updates.send(NetUpdate {
                snapshot,
                message,
                wifi_failed,
                vpn_login,
            });
            crate::wake::notify();
        }
        if status && !report() {
            return;
        }
    }
}

/// Everything that talks to BlueZ.
fn run_bt_worker(
    commands: Receiver<BtCmd>,
    coverage: &EventCoverage,
    sys: &Sender<SysCmd>,
    updates: &Sender<BtUpdate>,
) {
    let report = || sys.send(SysCmd::Bluetooth(read_bluetooth_status())).is_ok();
    if !report() {
        return;
    }
    loop {
        let covered = coverage.bluetooth.load(Ordering::Relaxed);
        // Three times rarer than the others.
        let wait = if covered {
            IDLE_INTERVAL
        } else {
            POLL_INTERVAL * 3
        };
        let Some(mut batch) = next_batch(&commands, wait) else {
            return;
        };
        let mut status = batch.is_empty() && !covered;
        if batch == [BtCmd::Status] {
            thread::sleep(Duration::from_millis(150));
            batch.extend(commands.try_iter());
        }

        let mut toggle: Option<bool> = None;
        let mut refresh: Option<bool> = None;
        let mut connect: Option<String> = None;
        let mut disconnect: Option<String> = None;
        let mut pair: Option<String> = None;
        for cmd in batch {
            match cmd {
                BtCmd::Status => status = true,
                BtCmd::Toggle(cur) => toggle = Some(cur),
                BtCmd::Refresh { scan } => refresh = Some(refresh.unwrap_or(false) || scan),
                BtCmd::Connect(mac) => connect = Some(mac),
                BtCmd::Disconnect(mac) => disconnect = Some(mac),
                BtCmd::Pair(mac) => pair = Some(mac),
            }
        }

        if let Some(cur) = toggle {
            toggle_bluetooth_blocking(cur);
            // Intel AX/AC Wi-Fi/BT combos (e.g. ThinkPad T590 AC-9560) need ~650ms to power up
            thread::sleep(Duration::from_millis(650));
            status = true;
        }
        let mut message = None;
        if let Some(mac) = connect {
            message = outcome(bluetooth::connect_device(&mac));
        }
        if let Some(mac) = disconnect {
            message = outcome(bluetooth::disconnect_device(&mac));
        }
        if let Some(mac) = pair {
            message = outcome(bluetooth::pair_and_connect(&mac));
        }
        if message.is_some() {
            refresh = refresh.or(Some(false));
            status = true;
        }
        if let Some(scan) = refresh {
            let snapshot = if scan {
                bluetooth::scan_for_devices(4)
            } else {
                bluetooth::query_bluetooth_snapshot()
            };
            let _ = updates.send(BtUpdate { snapshot, message });
            crate::wake::notify();
        }
        if status && !report() {
            return;
        }
    }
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
    if run_cmd_status_timeout(
        "wpctl",
        &["set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"],
        t,
    ) {
        return;
    }
    let _ = run_cmd_status_timeout(
        "pactl",
        &["set-source-mute", "@DEFAULT_SOURCE@", "toggle"],
        t,
    );
}

fn read_mic_muted() -> Option<bool> {
    let t = Duration::from_millis(900);
    if let Some(out) = run_cmd_output_timeout("wpctl", &["get-volume", "@DEFAULT_AUDIO_SOURCE@"], t)
        .filter(|o| o.status.success())
    {
        if let Some((_, muted)) = parse_wpctl_volume(&String::from_utf8_lossy(&out.stdout)) {
            return Some(muted);
        }
    }
    run_cmd_output_timeout("pactl", &["get-source-mute", "@DEFAULT_SOURCE@"], t)
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("yes"))
}

fn read_network_nmcli() -> Option<(NetKind, String, bool)> {
    let t = Duration::from_millis(1200);
    let wifi_on = run_cmd_output_timeout("nmcli", &["radio", "wifi"], t)
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .eq_ignore_ascii_case("enabled")
        })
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
                if is_wifi {
                    NetKind::Wifi
                } else {
                    NetKind::Ethernet
                },
                if is_wifi {
                    "Wi-Fi".to_string()
                } else {
                    format!("LAN ({name})")
                },
                is_wifi,
            ));
        }
    }
    Some((NetKind::Offline, "Offline".to_string(), false))
}

fn toggle_wifi_blocking(currently_enabled: bool) {
    let target = if currently_enabled { "off" } else { "on" };
    let _ = run_cmd_status_timeout(
        "nmcli",
        &["radio", "wifi", target],
        Duration::from_millis(1500),
    );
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
            let acquire_delay_lock =
                |p: &zbus::blocking::Proxy<'_>| -> Option<zbus::zvariant::OwnedFd> {
                    p.call::<_, _, zbus::zvariant::OwnedFd>(
                        "Inhibit",
                        &(
                            "sleep",
                            "VEXEL DE",
                            "Lock screen before system suspend",
                            "delay",
                        ),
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
    let _ = run_cmd_status_timeout(
        "bluetoothctl",
        &["power", target],
        Duration::from_millis(1500),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(queues: Queues, status_rx: Receiver<(SystemStatus, Changes)>) -> SystemWorker {
        SystemWorker {
            queues,
            status_rx,
            net_rx: mpsc::channel().1,
            bt_rx: mpsc::channel().1,
            audio_rx: mpsc::channel().1,
            mic_rx: mpsc::channel().1,
            sent: Cell::default(),
        }
    }

    #[test]
    fn an_older_reading_does_not_undo_what_the_user_just_set() {
        let (sys, sys_cmds) = mpsc::channel();
        let (status_tx, status_rx) = mpsc::channel();
        let queues = Queues {
            sys,
            net: mpsc::channel().0,
            bt: mpsc::channel().0,
        };
        let worker = worker(queues, status_rx);
        let status = |volume_pct, brightness_pct| SystemStatus {
            volume_pct,
            brightness_pct: Some(brightness_pct),
            ..SystemStatus::default()
        };
        let mut seen = Changes::default();
        let mut shown = status(50, 50);

        // The worker has handled the first press and is reading back when the second one comes.
        worker.set_volume(55);
        seen.count(&sys_cmds.try_recv().unwrap());
        worker.set_volume(60);
        shown.volume_pct = 60;
        let mut read = status(55, 40);
        read.net_label = "home".into();
        status_tx.send((read, seen)).unwrap();
        let next = worker.poll_latest(&shown).unwrap();
        assert_eq!((next.volume_pct, next.brightness_pct), (60, Some(40)));
        assert_eq!(next.net_label, "home");
        shown = next;

        worker.set_brightness(45);
        shown.brightness_pct = Some(45);
        seen.count(&sys_cmds.try_recv().unwrap());
        status_tx.send((status(59, 40), seen)).unwrap();
        let next = worker.poll_latest(&shown).unwrap();
        assert_eq!((next.volume_pct, next.brightness_pct), (59, Some(45)));

        // Once everything is handled, the real values count.
        seen.count(&sys_cmds.try_recv().unwrap());
        status_tx.send((status(59, 44), seen)).unwrap();
        assert_eq!(worker.poll_latest(&shown), Some(status(59, 44)));
        assert_eq!(worker.poll_latest(&shown), None);
    }

    #[test]
    fn every_key_press_of_a_batch_counts() {
        let batch = |cmds: Vec<SysCmd>| {
            let mut todo = Todo::default();
            for cmd in cmds {
                todo.add(cmd, &mut SystemStatus::default());
            }
            todo
        };
        let media = SysCmd::MediaControl;
        assert_eq!(
            batch(vec![media("next"), media("next"), media("previous")]).media,
            ["next", "next", "previous"]
        );
        let mute = || SysCmd::ToggleMute;
        assert_eq!(batch(vec![mute(), mute(), mute()]).toggle_mute, Some(true));
        assert_eq!(batch(vec![mute(), mute()]).toggle_mute, Some(false));
        // "Louder" after "mute" turns the sound on; the other way round it stays off.
        let louder = batch(vec![mute(), SysCmd::SetVolume(40)]);
        assert_eq!((louder.volume, louder.toggle_mute), (Some(40), None));
        let muted = batch(vec![SysCmd::SetVolume(40), mute()]);
        assert_eq!((muted.volume, muted.toggle_mute), (Some(40), Some(true)));
        // The microphone key shows the result, the button in the panel does so itself.
        let mic = |announce| SysCmd::ToggleMicMute { announce };
        assert!(batch(vec![mic(true)]).announce_mic);
        assert!(!batch(vec![mic(false)]).announce_mic);
        let twice = batch(vec![mic(true), mic(false)]);
        assert_eq!((twice.toggle_mic, twice.announce_mic), (Some(false), true));
    }

    #[test]
    fn a_switch_that_did_not_work_is_shown_as_it_was() {
        let mut status = SystemStatus::default();
        let before = status.clone();
        let mut todo = Todo::default();
        todo.add(SysCmd::WifiSwitched(true), &mut status);
        todo.add(
            SysCmd::Network(NetStatus {
                kind: before.net_kind,
                label: before.net_label.clone(),
                wifi_enabled: false,
            }),
            &mut status,
        );
        // Nothing changed for the worker, but the panel shows "on" by now.
        assert_eq!(status, before);
        assert!(todo.answer);
        let mut todo = Todo::default();
        todo.add(SysCmd::BluetoothSwitched(true), &mut status);
        assert!(todo.answer);
    }

    #[test]
    fn slow_actions_never_stand_in_front_of_volume_and_brightness() {
        let (sys, sys_cmds) = mpsc::channel();
        let (net, net_cmds) = mpsc::channel();
        let (bt, bt_cmds) = mpsc::channel();
        let worker = worker(Queues { sys, net, bt }, mpsc::channel().1);
        worker.connect_wifi("home".into(), None);
        worker.toggle_vpn("u".into(), false);
        worker.disconnect_net_device("wlan0".into());
        worker.refresh_network(true);
        worker.refresh_bluetooth(true);
        worker.pair_bt("AA".into());
        worker.connect_bt("AA".into());
        worker.disconnect_bt("AA".into());
        worker.queues.event(SysEvent::Net);
        worker.queues.event(SysEvent::Bluetooth);
        worker.set_volume(30);
        worker.set_brightness(40);
        assert_eq!(
            sys_cmds.try_iter().collect::<Vec<_>>(),
            [SysCmd::SetVolume(30), SysCmd::SetBrightness(40)]
        );
        assert_eq!(net_cmds.try_iter().count(), 5);
        assert_eq!(bt_cmds.try_iter().count(), 5);

        // The switch shows the new state while the other worker is still at it.
        worker.toggle_wifi(true);
        worker.toggle_bluetooth(false);
        assert_eq!(
            sys_cmds.try_iter().collect::<Vec<_>>(),
            [SysCmd::WifiSwitched(false), SysCmd::BluetoothSwitched(true)]
        );
        assert_eq!(net_cmds.try_recv(), Ok(NetCmd::Toggle(true)));
        assert_eq!(bt_cmds.try_recv(), Ok(BtCmd::Toggle(false)));
    }

    #[test]
    fn a_burst_of_commands_is_one_batch() {
        let (tx, rx) = mpsc::channel();
        for pct in 1..=20 {
            tx.send(SysCmd::SetVolume(pct)).unwrap();
        }
        assert_eq!(next_batch(&rx, Duration::ZERO).unwrap().len(), 20);
        assert_eq!(next_batch(&rx, Duration::ZERO), Some(Vec::new()));
        drop(tx);
        assert_eq!(next_batch(&rx, Duration::ZERO), None);
    }

    #[test]
    fn parses_wpctl_and_pactl_volumes() {
        assert_eq!(parse_wpctl_volume("Volume: 0.72\n"), Some((72, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.45 [MUTED]\n"),
            Some((45, true))
        );
        assert_eq!(
            parse_pactl_volume(
                "Volume: front-left: 42598 /  65% / -11.20 dB,   front-right: 42598 /  65%"
            ),
            Some(65)
        );
    }

    #[test]
    fn a_running_down_battery_is_announced_once_per_level() {
        let mut watch = BatteryWatch::default();
        let mut at = |percent, charging| {
            watch.update(Some(&BatteryStatus {
                percent,
                charging,
                full: false,
            }))
        };
        let low = Some(BatteryNews::Warn(BatteryWarning::Low));
        let critical = Some(BatteryNews::Warn(BatteryWarning::Critical));
        assert_eq!(at(16, false), None);
        assert_eq!(at(15, false), low);
        // Readings go up and down a little.
        assert_eq!(at(16, false), None);
        assert_eq!(at(15, false), None);
        assert_eq!(at(6, false), None);
        assert_eq!(at(5, false), critical);
        assert_eq!(at(4, false), None);
        assert_eq!(at(6, false), None);
        // Charging settles it, and the next discharge warns again.
        assert_eq!(at(6, true), Some(BatteryNews::Settled));
        assert_eq!(at(7, true), None);
        assert_eq!(at(5, false), critical);
        assert_eq!(watch.update(None), None);

        let mut desktop = BatteryWatch::default();
        assert_eq!(desktop.update(None), None);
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
        assert!(parse_bluetoothctl_powered(
            "Controller AA:BB\n\tPowered: yes\n"
        ));
        assert!(!parse_bluetoothctl_powered(
            "Controller AA:BB\n\tPowered: no\n"
        ));
        assert_eq!(
            parse_bluetoothctl_connected("Device 11:22:33:44:55:66 Sony WH-1000XM5\n"),
            Some("Sony WH-1000XM5".to_string())
        );
    }

    #[test]
    fn parses_playerctl_mpris_metadata() {
        let playing =
            parse_playerctl_metadata("Playing\tspotify\tDaft Punk\tVeridis Quo\n").unwrap();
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
