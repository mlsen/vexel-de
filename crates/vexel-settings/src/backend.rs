use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use vexel_protocol::ipc::{
    default_settings_socket_path, default_socket_path, peer_uid_matches, MAX_IPC_REQUEST_BYTES,
};

use crate::bt_agent::{self, AgentEvent, PairControl};
use crate::bt_pair::{PairAnswer, PairPrompt};
use vexel_protocol::sys::audio::{self, AudioSnapshot};
use vexel_protocol::sys::bluetooth::{self, BluetoothSnapshot};
use vexel_protocol::sys::datetime::{self, DateTimeSnapshot};
use vexel_protocol::sys::network::{self, ConnectionIp4, NetworkSnapshot};
use vexel_protocol::sys::power::{self, PowerProfile, PowerSnapshot};
use vexel_protocol::sys::tools::{self, DefaultAppSlot, DisksSnapshot, PrintersSnapshot};
use vexel_protocol::{
    IpcMethod, IpcRequest, NightLightMethod, OutputInfo, OutputTransform, SystemStats, Theme,
    VexelConfig, WindowInfo,
};

const CATPPUCCIN_FRAPPE_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");
const CATPPUCCIN_MACCHIATO_TOML: &str = include_str!("../../../themes/catppuccin-macchiato.toml");
const CATPPUCCIN_MOCHA_TOML: &str = include_str!("../../../themes/catppuccin-mocha.toml");
const CATPPUCCIN_LATTE_TOML: &str = include_str!("../../../themes/catppuccin-latte.toml");

#[derive(Debug, Clone)]
pub struct ThemeChoice {
    pub id: &'static str,
    pub name: &'static str,
    pub subtitle_key: &'static str,
    pub theme: Theme,
}

pub fn bundled_theme_choices() -> Vec<ThemeChoice> {
    vec![
        ThemeChoice {
            id: "catppuccin-frappe",
            name: "Catppuccin Frappé",
            subtitle_key: "settings.themes.catppuccin_frappe",
            theme: Theme::from_toml_str(CATPPUCCIN_FRAPPE_TOML)
                .expect("valid catppuccin-frappe theme"),
        },
        ThemeChoice {
            id: "catppuccin-macchiato",
            name: "Catppuccin Macchiato",
            subtitle_key: "settings.themes.catppuccin_macchiato",
            theme: Theme::from_toml_str(CATPPUCCIN_MACCHIATO_TOML)
                .expect("valid catppuccin-macchiato theme"),
        },
        ThemeChoice {
            id: "catppuccin-mocha",
            name: "Catppuccin Mocha",
            subtitle_key: "settings.themes.catppuccin_mocha",
            theme: Theme::from_toml_str(CATPPUCCIN_MOCHA_TOML)
                .expect("valid catppuccin-mocha theme"),
        },
        ThemeChoice {
            id: "catppuccin-latte",
            name: "Catppuccin Latte",
            subtitle_key: "settings.themes.catppuccin_latte",
            theme: Theme::from_toml_str(CATPPUCCIN_LATTE_TOML)
                .expect("valid catppuccin-latte theme"),
        },
    ]
}

pub fn fallback_theme() -> Theme {
    Theme::from_toml_str(CATPPUCCIN_FRAPPE_TOML).expect("valid embedded theme")
}

pub fn user_config_path() -> PathBuf {
    vexel_protocol::user_config_path()
        .unwrap_or_else(|| PathBuf::from("/tmp/.config/vexel/vexel.kdl"))
}

/// Whether a theme id names a theme the WM can load: bundled, or a
/// `<id>.toml` in one of the directories the WM takes themes from.
pub fn theme_is_installed(id: &str) -> bool {
    if bundled_theme_choices().iter().any(|t| t.id == id) {
        return true;
    }
    if id.is_empty() || id.contains('/') || id.contains("..") {
        return false;
    }
    let file = if id.ends_with(".toml") {
        id.to_string()
    } else {
        format!("{id}.toml")
    };
    let share = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(|p| p.join("share/vexel/themes")));
    [
        env::var_os("VEXEL_THEMES_DIR").map(PathBuf::from),
        Some(PathBuf::from("themes")),
        share,
        Some(PathBuf::from("/usr/share/vexel/themes")),
    ]
    .into_iter()
    .flatten()
    .any(|dir| dir.join(&file).is_file())
}

/// The effective config, the layers below the user's file (what saving
/// diffs against), the user's file and why it could not be parsed.
pub fn load_active_config() -> (VexelConfig, VexelConfig, PathBuf, Option<String>) {
    let user_path = user_config_path();
    let layered = VexelConfig::load_layers(
        vexel_protocol::system_config_path().as_deref(),
        Some(&user_path),
    );
    let mut config = layered.config;
    let dropped = config.retain_known_theme_binds(theme_is_installed);
    if !dropped.is_empty() {
        tracing::info!(binds = ?dropped, "dropping keybinds to themes that are no longer installed");
    }
    (config, layered.base, user_path, layered.user_error)
}

fn send_ipc(method: IpcMethod) -> Result<serde_json::Value, String> {
    let sock = default_socket_path();
    let stream = UnixStream::connect(&sock).map_err(|e| {
        vexel_i18n::tf(
            "settings.status.ipc_unreachable",
            &[
                ("path", &sock.display().to_string()),
                ("error", &e.to_string()),
            ],
        )
    })?;
    let resp = IpcRequest::new(1, method)
        .send_on(stream, Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    if let Some(err) = resp.error {
        Err(err.message)
    } else {
        Ok(resp.result.unwrap_or(serde_json::Value::Null))
    }
}

pub fn ipc_get_theme() -> Option<Theme> {
    send_ipc(IpcMethod::GetTheme)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
}

pub fn ipc_get_stats() -> Option<SystemStats> {
    send_ipc(IpcMethod::GetStats)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
}

/// How the running compositor applies Night Light (`None` when it can't be asked).
pub fn ipc_night_light_method() -> Option<NightLightMethod> {
    send_ipc(IpcMethod::GetNightLight)
        .ok()
        .and_then(|v| serde_json::from_value::<vexel_protocol::NightLightInfo>(v).ok())
        .map(|info| info.method)
}

pub fn ipc_list_outputs() -> Vec<OutputInfo> {
    send_ipc(IpcMethod::ListOutputs)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub fn ipc_set_theme(name: &str) -> Result<(), String> {
    send_ipc(IpcMethod::SetTheme {
        name: name.to_string(),
    })
    .map(|_| ())
}

pub fn ipc_set_scale(scale: f32) -> Result<(), String> {
    send_ipc(IpcMethod::SetScale { scale }).map(|_| ())
}

pub fn ipc_set_output_scale(name: &str, scale: f32) -> Result<(), String> {
    send_ipc(IpcMethod::SetOutputScale {
        name: name.to_string(),
        scale,
    })
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub fn ipc_set_output_config(
    name: &str,
    x: Option<i32>,
    y: Option<i32>,
    transform: Option<OutputTransform>,
    primary: Option<bool>,
    width: Option<i32>,
    height: Option<i32>,
    refresh_mhz: Option<i32>,
) -> Result<(), String> {
    send_ipc(IpcMethod::SetOutputConfig {
        name: name.to_string(),
        x,
        y,
        transform,
        primary,
        width,
        height,
        refresh_mhz,
    })
    .map(|_| ())
}

/// Asks the compositor to hand combinations that are in use to this window while a shortcut is
/// being recorded.
pub fn ipc_capture_shortcuts(enabled: bool) -> Result<(), String> {
    send_ipc(IpcMethod::CaptureShortcuts { enabled }).map(|_| ())
}

pub fn ipc_reset_output_positions() -> Result<(), String> {
    send_ipc(IpcMethod::ResetOutputPositions).map(|_| ())
}

pub fn ipc_reload() -> Result<(), String> {
    send_ipc(IpcMethod::Reload).map(|_| ())
}

pub fn ipc_set_locale(locale: &str) -> Result<(), String> {
    send_ipc(IpcMethod::SetLocale {
        locale: locale.to_string(),
    })
    .map(|_| ())
}

pub fn ipc_spawn(cmd: &str) {
    let _ = send_ipc(IpcMethod::Spawn {
        command: cmd.to_string(),
    });
}

pub fn ipc_focus_settings_window() {
    if let Ok(val) = send_ipc(IpcMethod::ListWindows) {
        if let Ok(windows) = serde_json::from_value::<Vec<WindowInfo>>(val) {
            if let Some(win) = windows
                .iter()
                .find(|w| w.app_id.eq_ignore_ascii_case("vexel-settings"))
            {
                let _ = send_ipc(IpcMethod::FocusWindow { id: win.id });
            }
        }
    }
}

/// Forward exactly one command. A closed socket, timeout or unrelated
/// response does not mean the requested page was opened.
fn forward_request(page: Option<&str>, mut writer: impl Write, mut reader: impl Read) -> bool {
    let command = match page.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) if p.contains(['\n', '\r', '\0']) || p.len() + 6 > MAX_IPC_REQUEST_BYTES => {
            return false;
        }
        Some(p) => format!("page {p}\n"),
        None => "focus\n".to_string(),
    };
    let mut ack = [0; 3];
    writer.write_all(command.as_bytes()).is_ok()
        && writer.flush().is_ok()
        && reader.read_exact(&mut ack).is_ok()
        && ack == *b"ok\n"
}

pub fn try_forward_to_running_instance(page_arg: Option<&str>) -> bool {
    let Ok(stream) = UnixStream::connect(default_settings_socket_path()) else {
        return false;
    };
    let timeout = Some(Duration::from_millis(500));
    if !peer_uid_matches(&stream)
        || stream.set_read_timeout(timeout).is_err()
        || stream.set_write_timeout(timeout).is_err()
        || !forward_request(page_arg, &stream, &stream)
    {
        return false;
    }
    ipc_focus_settings_window();
    true
}

#[derive(Debug, Clone)]
pub struct HostInfo {
    pub hostname: String,
    pub os_name: String,
    pub kernel: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub ram_total_gib: f64,
    pub wayland_display: String,
}

pub fn read_host_info() -> HostInfo {
    let hostname = fs::read_to_string("/etc/hostname")
        .or_else(|_| fs::read_to_string("/proc/sys/kernel/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "linux".to_string());

    let os_name = fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|raw| {
            raw.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "Linux".to_string());

    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| format!("Linux {}", s.trim()))
        .unwrap_or_else(|_| "Linux".to_string());

    let mut cpu_model = "Unknown CPU".to_string();
    let mut cpu_cores = 0usize;
    if let Ok(raw) = fs::read_to_string("/proc/cpuinfo") {
        for line in raw.lines() {
            if line.starts_with("processor") {
                cpu_cores += 1;
            } else if cpu_model == "Unknown CPU" && line.starts_with("model name") {
                if let Some((_, rhs)) = line.split_once(':') {
                    cpu_model = rhs.trim().to_string();
                }
            }
        }
    }

    let ram_kib = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|raw| {
            raw.lines().find_map(|l| {
                l.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        })
        .unwrap_or(0);

    let wayland_display = env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".to_string());

    HostInfo {
        hostname,
        os_name,
        kernel,
        cpu_model,
        cpu_cores: cpu_cores.max(1),
        ram_total_gib: ram_kib as f64 / (1024.0 * 1024.0),
        wayland_display,
    }
}

#[derive(Debug, Clone)]
pub struct AudioNetStatus {
    pub volume_pct: u8,
    pub muted: bool,
    pub net_online: bool,
    pub net_label: String,
    pub wifi_enabled: bool,
}

impl Default for AudioNetStatus {
    fn default() -> Self {
        Self {
            volume_pct: 65,
            muted: false,
            net_online: false,
            net_label: "...".to_string(),
            wifi_enabled: false,
        }
    }
}

enum SysCmd {
    Refresh,
    SetVolume(u8),
    ToggleMute,
}

pub struct SysControlWorker {
    tx: Sender<SysCmd>,
    rx: Receiver<AudioNetStatus>,
}

impl SysControlWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SysCmd>();
        let (st_tx, st_rx) = crate::waker::channel::<AudioNetStatus>();

        let _ = thread::Builder::new()
            .name("vexel-settings-sys".into())
            .spawn(move || {
                let mut last_status = query_audio_net();
                let _ = st_tx.send(last_status.clone());
                while let Ok(first) = cmd_rx.recv() {
                    // Coalesce bursty slider commands
                    let mut last_vol: Option<u8> = None;
                    let mut toggle_mute = false;
                    let mut want_full = false;

                    let mut handle = |c: SysCmd| match c {
                        SysCmd::Refresh => want_full = true,
                        SysCmd::SetVolume(v) => last_vol = Some(v),
                        SysCmd::ToggleMute => toggle_mute = !toggle_mute,
                    };
                    handle(first);
                    while let Ok(next) = cmd_rx.try_recv() {
                        handle(next);
                    }

                    if let Some(v) = last_vol {
                        apply_volume(v);
                    }
                    if toggle_mute {
                        apply_toggle_mute();
                    }
                    if want_full {
                        last_status = query_audio_net();
                    } else {
                        // Fast audio-only refresh so dragging volume slider never runs slow nmcli calls!
                        query_audio_only(&mut last_status);
                    }
                    let _ = st_tx.send(last_status.clone());
                }
            });

        Self {
            tx: cmd_tx,
            rx: st_rx,
        }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(SysCmd::Refresh);
    }

    pub fn set_volume(&self, pct: u8) {
        let _ = self.tx.send(SysCmd::SetVolume(pct.min(100)));
    }

    pub fn toggle_mute(&self) {
        let _ = self.tx.send(SysCmd::ToggleMute);
    }

    pub fn poll_latest(&self) -> Option<AudioNetStatus> {
        let mut latest = None;
        while let Ok(st) = self.rx.try_recv() {
            latest = Some(st);
        }
        latest
    }
}

/// Tells the window how a command went. The state is sent along after a failure too: the
/// window shows a flipped switch at once and has to take that back.
fn report<E>(
    tx: &crate::waker::WakeSender<E>,
    res: Result<String, String>,
    error: impl FnOnce(String) -> E,
    state: impl FnOnce(Option<String>) -> E,
) {
    let msg = match res {
        Ok(msg) => Some(msg),
        Err(err) => {
            let _ = tx.send(error(err));
            None
        }
    };
    let _ = tx.send(state(msg));
}

#[derive(Debug, Clone)]
pub enum NetEvent {
    Snapshot(NetworkSnapshot, Option<String>),
    /// The IPv4 settings of this connection for the editor.
    ConnectionIp4(String, Result<ConnectionIp4, String>),
    /// Connecting to this Wi-Fi network failed: its password may have changed.
    WifiFailed {
        ssid: String,
        error: String,
    },
    Error(String),
}

enum NetCmd {
    Refresh {
        rescan: bool,
    },
    SetWifi(bool),
    ConnectWifi {
        ssid: String,
        password: Option<String>,
    },
    DisconnectDevice(String),
    ActivateConn(String),
    DeactivateConn(String),
    DeleteConn(String),
    SetAutoconnect(String, bool),
    LoadConnIp4(String),
    SaveConnIp4 {
        uuid: String,
        manual: bool,
        addr: String,
        gateway: String,
        dns: String,
    },
    ToggleHotspot {
        enable: bool,
        ssid: String,
        password: String,
    },
}

pub struct NetworkWorker {
    tx: Sender<NetCmd>,
    rx: Receiver<NetEvent>,
}

impl NetworkWorker {
    pub fn spawn() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<NetCmd>();
        let (ev_tx, rx) = crate::waker::channel::<NetEvent>();

        let _ = thread::Builder::new()
            .name("vexel-settings-net".into())
            .spawn(move || {
                let state = |msg| NetEvent::Snapshot(network::query_network_snapshot(false), msg);
                let done = |res| report(&ev_tx, res, NetEvent::Error, state);
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        NetCmd::Refresh { rescan } => {
                            let snap = network::query_network_snapshot(rescan);
                            let _ = ev_tx.send(NetEvent::Snapshot(snap, None));
                        }
                        NetCmd::SetWifi(en) => {
                            let res = network::set_wifi_enabled(en);
                            thread::sleep(Duration::from_millis(350));
                            done(res);
                        }
                        NetCmd::ConnectWifi { ssid, password } => {
                            let res = match password.as_deref() {
                                Some(pw) => network::connect_wifi_with_new_key(&ssid, pw),
                                None => network::connect_wifi(&ssid, None),
                            };
                            let failed = |error| NetEvent::WifiFailed { ssid, error };
                            report(&ev_tx, res, failed, state);
                        }
                        NetCmd::DisconnectDevice(dev) => done(network::disconnect_device(&dev)),
                        NetCmd::ActivateConn(id) => done(network::activate_connection(&id)),
                        NetCmd::DeactivateConn(id) => done(network::deactivate_connection(&id)),
                        NetCmd::DeleteConn(id) => {
                            let files = crate::vpn::imported_files(&id);
                            let res = network::delete_connection(&id);
                            if res.is_ok() {
                                for file in files {
                                    let _ = fs::remove_file(file);
                                }
                            }
                            done(res);
                        }
                        NetCmd::SetAutoconnect(id, en) => {
                            done(network::set_connection_autoconnect(&id, en))
                        }
                        NetCmd::LoadConnIp4(uuid) => {
                            let ip4 = network::read_connection_ip4(&uuid);
                            let _ = ev_tx.send(NetEvent::ConnectionIp4(uuid, ip4));
                        }
                        NetCmd::SaveConnIp4 {
                            uuid,
                            manual,
                            addr,
                            gateway,
                            dns,
                        } => done(network::set_connection_ip4(
                            &uuid, manual, &addr, &gateway, &dns,
                        )),
                        NetCmd::ToggleHotspot {
                            enable,
                            ssid,
                            password,
                        } => done(network::toggle_hotspot(enable, &ssid, &password)),
                    }
                }
            });

        Self { tx, rx }
    }

    pub fn refresh(&self, rescan: bool) {
        let _ = self.tx.send(NetCmd::Refresh { rescan });
    }
    pub fn set_wifi(&self, enabled: bool) {
        let _ = self.tx.send(NetCmd::SetWifi(enabled));
    }
    pub fn connect_wifi(&self, ssid: String, password: Option<String>) {
        let _ = self.tx.send(NetCmd::ConnectWifi { ssid, password });
    }
    pub fn disconnect_device(&self, dev: String) {
        let _ = self.tx.send(NetCmd::DisconnectDevice(dev));
    }
    pub fn activate_conn(&self, uuid: String) {
        let _ = self.tx.send(NetCmd::ActivateConn(uuid));
    }
    pub fn deactivate_conn(&self, uuid: String) {
        let _ = self.tx.send(NetCmd::DeactivateConn(uuid));
    }
    pub fn delete_conn(&self, uuid: String) {
        let _ = self.tx.send(NetCmd::DeleteConn(uuid));
    }
    pub fn set_autoconnect(&self, uuid: String, enabled: bool) {
        let _ = self.tx.send(NetCmd::SetAutoconnect(uuid, enabled));
    }
    pub fn load_conn_ip4(&self, uuid: String) {
        let _ = self.tx.send(NetCmd::LoadConnIp4(uuid));
    }
    pub fn save_conn_ip4(
        &self,
        uuid: String,
        manual: bool,
        addr: String,
        gateway: String,
        dns: String,
    ) {
        let _ = self.tx.send(NetCmd::SaveConnIp4 {
            uuid,
            manual,
            addr,
            gateway,
            dns,
        });
    }
    pub fn toggle_hotspot(&self, enable: bool, ssid: String, password: String) {
        let _ = self.tx.send(NetCmd::ToggleHotspot {
            enable,
            ssid,
            password,
        });
    }
    pub fn poll_event(&self) -> Option<NetEvent> {
        self.rx.try_recv().ok()
    }
}

#[derive(Debug, Clone)]
pub enum BtEvent {
    Snapshot(BluetoothSnapshot, Option<String>),
    Error(String),
    /// BlueZ asks or shows something while a device is being paired.
    PairPrompt(PairPrompt),
    /// BlueZ took its last question back.
    PairPromptWithdrawn,
    /// The pairing is over; its result follows as `Snapshot` or `Error`.
    PairEnded,
}

enum BtCmd {
    Refresh,
    Scan,
    SetPower(bool),
    SetDiscoverable(bool),
    Connect(String),
    Disconnect(String),
    Pair(String),
    Trust(String, bool),
    Remove(String),
}

pub struct BluetoothWorker {
    tx: Sender<BtCmd>,
    rx: Receiver<BtEvent>,
    /// Reaches the pairing in progress: the worker thread itself is blocked in it.
    pair_ctl: PairControl,
}

impl BluetoothWorker {
    pub fn spawn() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<BtCmd>();
        let (ev_tx, rx) = crate::waker::channel::<BtEvent>();
        let pair_ctl = PairControl::default();
        let ctl = pair_ctl.clone();

        let _ = thread::Builder::new()
            .name("vexel-settings-bt".into())
            .spawn(move || {
                let state = |msg| BtEvent::Snapshot(bluetooth::query_bluetooth_snapshot(), msg);
                let done = |res| report(&ev_tx, res, BtEvent::Error, state);
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        BtCmd::Refresh => {
                            let snap = bluetooth::query_bluetooth_snapshot();
                            let _ = ev_tx.send(BtEvent::Snapshot(snap, None));
                        }
                        BtCmd::Scan => {
                            let snap = bluetooth::scan_for_devices(5);
                            let _ = ev_tx.send(BtEvent::Snapshot(snap, None));
                        }
                        BtCmd::SetPower(on) => {
                            let res = bluetooth::set_powered(on);
                            thread::sleep(Duration::from_millis(500));
                            done(res);
                        }
                        BtCmd::SetDiscoverable(on) => done(bluetooth::set_discoverable(on)),
                        BtCmd::Connect(mac) => done(bluetooth::connect_device(&mac)),
                        BtCmd::Disconnect(mac) => done(bluetooth::disconnect_device(&mac)),
                        BtCmd::Pair(mac) => {
                            let prompts = ev_tx.clone();
                            let notify: bt_agent::Notify = Arc::new(move |ev| {
                                let _ = prompts.send(match ev {
                                    AgentEvent::Prompt(p) => BtEvent::PairPrompt(p),
                                    AgentEvent::Withdrawn => BtEvent::PairPromptWithdrawn,
                                });
                            });
                            let res = bt_agent::pair_device(&mac, notify, &ctl);
                            let _ = ev_tx.send(BtEvent::PairEnded);
                            // The list changes either way: a failed attempt can leave the
                            // device known to BlueZ, a cancelled one removes it again.
                            done(res);
                        }
                        BtCmd::Trust(mac, tr) => done(bluetooth::set_trusted(&mac, tr)),
                        BtCmd::Remove(mac) => done(bluetooth::remove_device(&mac)),
                    }
                }
            });

        Self { tx, rx, pair_ctl }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(BtCmd::Refresh);
    }
    pub fn scan(&self) {
        let _ = self.tx.send(BtCmd::Scan);
    }
    pub fn set_power(&self, on: bool) {
        let _ = self.tx.send(BtCmd::SetPower(on));
    }
    pub fn set_discoverable(&self, on: bool) {
        let _ = self.tx.send(BtCmd::SetDiscoverable(on));
    }
    pub fn connect(&self, mac: String) {
        let _ = self.tx.send(BtCmd::Connect(mac));
    }
    pub fn disconnect(&self, mac: String) {
        let _ = self.tx.send(BtCmd::Disconnect(mac));
    }
    pub fn pair(&self, mac: String) {
        self.pair_ctl.reset();
        let _ = self.tx.send(BtCmd::Pair(mac));
    }
    /// The user's reply to the prompt of the pairing in progress.
    pub fn pair_answer(&self, answer: PairAnswer) {
        self.pair_ctl.answer(answer);
    }
    /// Calls the pairing in progress off.
    pub fn pair_cancel(&self) {
        self.pair_ctl.cancel();
    }
    pub fn trust(&self, mac: String, trusted: bool) {
        let _ = self.tx.send(BtCmd::Trust(mac, trusted));
    }
    pub fn remove(&self, mac: String) {
        let _ = self.tx.send(BtCmd::Remove(mac));
    }
    pub fn poll_event(&self) -> Option<BtEvent> {
        self.rx.try_recv().ok()
    }
}

enum AudioCmd {
    Refresh,
    SelectSink(String),
    SelectSource(String),
    SetMicVol(u8),
    ToggleMicMute,
    SetStreamVol(u32, u8),
    SetStreamMute(u32, bool),
}

pub struct AudioWorker {
    tx: Sender<AudioCmd>,
    rx: Receiver<AudioSnapshot>,
}

impl AudioWorker {
    pub fn spawn() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<AudioCmd>();
        let (st_tx, rx) = crate::waker::channel::<AudioSnapshot>();

        let _ = thread::Builder::new()
            .name("vexel-settings-audio".into())
            .spawn(move || {
                while let Ok(first) = cmd_rx.recv() {
                    // Coalesce slider drags / repeated clicks: apply only the latest value per
                    // target and query the (5-spawn) snapshot once per burst.
                    let mut sink: Option<String> = None;
                    let mut source: Option<String> = None;
                    let mut mic_vol: Option<u8> = None;
                    let mut mic_toggles = 0u32;
                    let mut stream_vol: Vec<(u32, u8)> = Vec::new();
                    let mut stream_mute: Vec<(u32, bool)> = Vec::new();
                    let mut apply = |cmd: AudioCmd| match cmd {
                        AudioCmd::Refresh => {}
                        AudioCmd::SelectSink(name) => sink = Some(name),
                        AudioCmd::SelectSource(name) => source = Some(name),
                        AudioCmd::SetMicVol(pct) => mic_vol = Some(pct),
                        AudioCmd::ToggleMicMute => mic_toggles += 1,
                        AudioCmd::SetStreamVol(idx, pct) => {
                            stream_vol.retain(|(i, _)| *i != idx);
                            stream_vol.push((idx, pct));
                        }
                        AudioCmd::SetStreamMute(idx, mute) => {
                            stream_mute.retain(|(i, _)| *i != idx);
                            stream_mute.push((idx, mute));
                        }
                    };
                    apply(first);
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        apply(cmd);
                    }

                    if let Some(name) = sink {
                        let _ = audio::set_default_sink(&name);
                    }
                    if let Some(name) = source {
                        let _ = audio::set_default_source(&name);
                    }
                    if let Some(pct) = mic_vol {
                        let _ = audio::set_source_volume("@DEFAULT_SOURCE@", pct);
                    }
                    if mic_toggles % 2 == 1 {
                        let _ = audio::toggle_source_mute("@DEFAULT_SOURCE@");
                    }
                    for (idx, pct) in stream_vol {
                        let _ = audio::set_stream_volume(idx, pct);
                    }
                    for (idx, mute) in stream_mute {
                        let _ = audio::set_stream_mute(idx, mute);
                    }
                    let _ = st_tx.send(audio::query_audio_snapshot());
                }
            });

        Self { tx, rx }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(AudioCmd::Refresh);
    }
    pub fn select_sink(&self, name: String) {
        let _ = self.tx.send(AudioCmd::SelectSink(name));
    }
    pub fn select_source(&self, name: String) {
        let _ = self.tx.send(AudioCmd::SelectSource(name));
    }
    pub fn set_mic_vol(&self, pct: u8) {
        let _ = self.tx.send(AudioCmd::SetMicVol(pct.min(100)));
    }
    pub fn toggle_mic_mute(&self) {
        let _ = self.tx.send(AudioCmd::ToggleMicMute);
    }
    pub fn set_stream_vol(&self, idx: u32, pct: u8) {
        let _ = self.tx.send(AudioCmd::SetStreamVol(idx, pct.min(100)));
    }
    pub fn set_stream_mute(&self, idx: u32, mute: bool) {
        let _ = self.tx.send(AudioCmd::SetStreamMute(idx, mute));
    }
    pub fn poll_snapshot(&self) -> Option<AudioSnapshot> {
        let mut latest = None;
        while let Ok(s) = self.rx.try_recv() {
            latest = Some(s);
        }
        latest
    }
}

#[derive(Debug, Clone)]
pub enum PowerEvent {
    Snapshot(PowerSnapshot, Option<String>),
    Error(String),
}

enum PowerCmd {
    Refresh,
    SetProfile(PowerProfile),
    SetChargeLimit(String, u8),
    SuspendNow,
}

pub struct PowerWorker {
    tx: Sender<PowerCmd>,
    rx: Receiver<PowerEvent>,
}

impl PowerWorker {
    pub fn spawn() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<PowerCmd>();
        let (ev_tx, rx) = crate::waker::channel::<PowerEvent>();
        let _ = thread::Builder::new()
            .name("vexel-settings-power".into())
            .spawn(move || {
                let state = |msg| PowerEvent::Snapshot(power::query_power_snapshot(), msg);
                let done = |res| report(&ev_tx, res, PowerEvent::Error, state);
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        PowerCmd::Refresh => {
                            let _ = ev_tx
                                .send(PowerEvent::Snapshot(power::query_power_snapshot(), None));
                        }
                        PowerCmd::SetProfile(p) => done(power::set_power_profile(p)),
                        PowerCmd::SetChargeLimit(bat, pct) => {
                            done(power::set_charge_limit(&bat, pct))
                        }
                        PowerCmd::SuspendNow => {
                            if let Err(e) = power::suspend_system() {
                                let _ = ev_tx.send(PowerEvent::Error(e));
                            }
                        }
                    }
                }
            });
        Self { tx, rx }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(PowerCmd::Refresh);
    }
    pub fn set_profile(&self, p: PowerProfile) {
        let _ = self.tx.send(PowerCmd::SetProfile(p));
    }
    pub fn set_charge_limit(&self, bat: String, pct: u8) {
        let _ = self.tx.send(PowerCmd::SetChargeLimit(bat, pct));
    }
    pub fn suspend_now(&self) {
        let _ = self.tx.send(PowerCmd::SuspendNow);
    }
    pub fn poll_event(&self) -> Option<PowerEvent> {
        self.rx.try_recv().ok()
    }
}

#[derive(Debug, Clone)]
pub enum TimeEvent {
    Snapshot(DateTimeSnapshot, Option<String>),
    Error(String),
}

enum TimeCmd {
    Refresh { include_zones: bool },
    SetNtp(bool),
    SetNtpServers(String),
    SetTimezone(String),
    SetManualTime(String),
}

pub struct TimeWorker {
    tx: Sender<TimeCmd>,
    rx: Receiver<TimeEvent>,
}

impl TimeWorker {
    pub fn spawn() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<TimeCmd>();
        let (ev_tx, rx) = crate::waker::channel::<TimeEvent>();
        let _ = thread::Builder::new()
            .name("vexel-settings-time".into())
            .spawn(move || {
                let mut cached_zones: Vec<String> = Vec::new();
                while let Ok(cmd) = cmd_rx.recv() {
                    let mut handle_res = |res: Result<String, String>| match res {
                        Ok(m) => {
                            let mut snap =
                                datetime::query_datetime_snapshot(cached_zones.is_empty());
                            if snap.timezones.is_empty() {
                                snap.timezones = cached_zones.clone();
                            } else {
                                cached_zones = snap.timezones.clone();
                            }
                            let _ = ev_tx.send(TimeEvent::Snapshot(snap, Some(m)));
                        }
                        Err(e) => {
                            let _ = ev_tx.send(TimeEvent::Error(e));
                        }
                    };
                    match cmd {
                        TimeCmd::Refresh { include_zones } => {
                            let need_z = include_zones && cached_zones.is_empty();
                            let mut snap = datetime::query_datetime_snapshot(need_z);
                            if snap.timezones.is_empty() {
                                snap.timezones = cached_zones.clone();
                            } else {
                                cached_zones = snap.timezones.clone();
                            }
                            let _ = ev_tx.send(TimeEvent::Snapshot(snap, None));
                        }
                        TimeCmd::SetNtp(en) => handle_res(datetime::set_ntp(en)),
                        TimeCmd::SetNtpServers(srvs) => {
                            handle_res(datetime::set_ntp_servers(&srvs))
                        }
                        TimeCmd::SetTimezone(tz) => handle_res(datetime::set_timezone(&tz)),
                        TimeCmd::SetManualTime(dt) => handle_res(datetime::set_manual_time(&dt)),
                    }
                }
            });
        Self { tx, rx }
    }

    pub fn refresh(&self, include_zones: bool) {
        let _ = self.tx.send(TimeCmd::Refresh { include_zones });
    }
    pub fn set_ntp(&self, enabled: bool) {
        let _ = self.tx.send(TimeCmd::SetNtp(enabled));
    }
    pub fn set_ntp_servers(&self, servers: String) {
        let _ = self.tx.send(TimeCmd::SetNtpServers(servers));
    }
    pub fn set_timezone(&self, tz: String) {
        let _ = self.tx.send(TimeCmd::SetTimezone(tz));
    }
    pub fn set_manual_time(&self, dt: String) {
        let _ = self.tx.send(TimeCmd::SetManualTime(dt));
    }
    pub fn poll_event(&self) -> Option<TimeEvent> {
        self.rx.try_recv().ok()
    }
}

#[derive(Debug, Clone)]
pub enum ToolsEvent {
    DefaultApps(Vec<DefaultAppSlot>, Option<String>),
    Printers(PrintersSnapshot, Option<String>),
    Disks(DisksSnapshot, Option<String>),
    /// Which file systems UDisks can create (sent once, with the first disk refresh).
    FsSupport(Vec<(crate::disks::FsKind, Option<String>)>),
    Error(String),
}

enum ToolsCmd {
    RefreshApps,
    SetDefaultApp(String, Vec<String>),
    RefreshPrinters { discover: bool },
    SetDefaultPrinter(String),
    TestPage(String),
    CancelJob(String),
    AddPrinterUri(String),
    RefreshDisks,
    MountPart(String),
    UnmountPart(String),
    EjectDisk(String),
}

pub struct ToolsWorker {
    tx: Sender<ToolsCmd>,
    rx: Receiver<ToolsEvent>,
}

impl ToolsWorker {
    pub fn spawn() -> Self {
        let (tx, cmd_rx) = mpsc::channel::<ToolsCmd>();
        let (ev_tx, rx) = crate::waker::channel::<ToolsEvent>();
        let _ = thread::Builder::new()
            .name("vexel-settings-tools".into())
            .spawn(move || {
                let mut fs_support_sent = false;
                let apps = |msg| ToolsEvent::DefaultApps(tools::query_default_apps(), msg);
                let printers =
                    |msg| ToolsEvent::Printers(tools::query_printers_snapshot(false), msg);
                let disks = |msg| ToolsEvent::Disks(tools::query_disks_snapshot(), msg);
                let error = ToolsEvent::Error;
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        ToolsCmd::RefreshApps => {
                            let _ = ev_tx
                                .send(ToolsEvent::DefaultApps(tools::query_default_apps(), None));
                        }
                        ToolsCmd::SetDefaultApp(id, mimes) => {
                            report(&ev_tx, tools::set_default_app(&id, &mimes), error, apps)
                        }
                        ToolsCmd::RefreshPrinters { discover } => {
                            let _ = ev_tx.send(ToolsEvent::Printers(
                                tools::query_printers_snapshot(discover),
                                None,
                            ));
                        }
                        ToolsCmd::SetDefaultPrinter(name) => {
                            report(&ev_tx, tools::set_default_printer(&name), error, printers)
                        }
                        ToolsCmd::TestPage(name) => {
                            report(&ev_tx, tools::print_test_page(&name), error, printers)
                        }
                        ToolsCmd::CancelJob(id) => {
                            report(&ev_tx, tools::cancel_print_job(&id), error, printers)
                        }
                        ToolsCmd::AddPrinterUri(uri) => {
                            report(&ev_tx, tools::add_discovered_printer(&uri), error, printers)
                        }
                        ToolsCmd::RefreshDisks => {
                            let _ =
                                ev_tx.send(ToolsEvent::Disks(tools::query_disks_snapshot(), None));
                            if !fs_support_sent {
                                fs_support_sent = true;
                                let _ = ev_tx
                                    .send(ToolsEvent::FsSupport(crate::disks::query_fs_support()));
                            }
                        }
                        ToolsCmd::MountPart(p) => {
                            report(&ev_tx, tools::mount_partition(&p), error, disks)
                        }
                        ToolsCmd::UnmountPart(p) => {
                            report(&ev_tx, tools::unmount_partition(&p), error, disks)
                        }
                        ToolsCmd::EjectDisk(p) => {
                            report(&ev_tx, tools::eject_disk(&p), error, disks)
                        }
                    }
                }
            });
        Self { tx, rx }
    }

    pub fn refresh_apps(&self) {
        let _ = self.tx.send(ToolsCmd::RefreshApps);
    }
    pub fn set_default_app(&self, desktop_id: String, mimes: Vec<String>) {
        let _ = self.tx.send(ToolsCmd::SetDefaultApp(desktop_id, mimes));
    }
    pub fn refresh_printers(&self, discover: bool) {
        let _ = self.tx.send(ToolsCmd::RefreshPrinters { discover });
    }
    pub fn set_default_printer(&self, name: String) {
        let _ = self.tx.send(ToolsCmd::SetDefaultPrinter(name));
    }
    pub fn print_test_page(&self, name: String) {
        let _ = self.tx.send(ToolsCmd::TestPage(name));
    }
    pub fn cancel_job(&self, id: String) {
        let _ = self.tx.send(ToolsCmd::CancelJob(id));
    }
    pub fn add_printer_uri(&self, uri: String) {
        let _ = self.tx.send(ToolsCmd::AddPrinterUri(uri));
    }
    pub fn refresh_disks(&self) {
        let _ = self.tx.send(ToolsCmd::RefreshDisks);
    }
    pub fn mount_part(&self, path: String) {
        let _ = self.tx.send(ToolsCmd::MountPart(path));
    }
    pub fn unmount_part(&self, path: String) {
        let _ = self.tx.send(ToolsCmd::UnmountPart(path));
    }
    pub fn eject_disk(&self, path: String) {
        let _ = self.tx.send(ToolsCmd::EjectDisk(path));
    }
    pub fn poll_event(&self) -> Option<ToolsEvent> {
        self.rx.try_recv().ok()
    }
}

/// Bounded subprocess helpers: a hung PipeWire/NetworkManager can no longer block the
/// settings worker forever (previously plain `Command::output()` without a timeout).
fn cmd_out(prog: &str, args: &[&str]) -> Option<std::process::Output> {
    vexel_protocol::sys::run_cmd_timeout(prog, args, Duration::from_millis(1500))
}

fn cmd_ok(prog: &str, args: &[&str]) -> bool {
    cmd_out(prog, args)
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn query_audio_only(st: &mut AudioNetStatus) {
    if let Some(out) = cmd_out("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            st.muted = txt.contains("MUTED");
            if let Some(num) = txt
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<f32>().ok())
            {
                st.volume_pct = (num * 100.0).round().clamp(0.0, 100.0) as u8;
            }
        }
    } else if let Some(out) = cmd_out("pactl", &["get-sink-volume", "@DEFAULT_SINK@"]) {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            if let Some(pct) = txt
                .split_whitespace()
                .find_map(|tok| tok.strip_suffix('%')?.parse::<u8>().ok())
            {
                st.volume_pct = pct.min(100);
            }
        }
        if let Some(mout) = cmd_out("pactl", &["get-sink-mute", "@DEFAULT_SINK@"]) {
            if mout.status.success() {
                st.muted = String::from_utf8_lossy(&mout.stdout).contains("yes");
            }
        }
    }
}

fn query_audio_net() -> AudioNetStatus {
    let mut st = AudioNetStatus::default();
    query_audio_only(&mut st);

    if let Some(out) = cmd_out("nmcli", &["-t", "-f", "TYPE,STATE,CONNECTION", "device"]) {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            let mut eth_found: Option<String> = None;
            let mut wifi_found: Option<String> = None;
            for line in txt.lines() {
                let mut fields = Vec::new();
                let mut cur = String::new();
                let mut chars = line.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        if let Some(next) = chars.next() {
                            cur.push(next);
                        }
                    } else if c == ':' {
                        fields.push(std::mem::take(&mut cur));
                    } else {
                        cur.push(c);
                    }
                }
                fields.push(cur);
                if fields.len() >= 3 && fields[1].starts_with("connected") {
                    // Only consider real physical network interfaces (skip loopback `lo`, docker0, virbr0, tun)
                    match fields[0].as_str() {
                        "ethernet" => eth_found = Some(format!("LAN: {}", fields[2])),
                        "wifi" => wifi_found = Some(format!("WLAN: {}", fields[2])),
                        _ => {}
                    }
                }
            }
            if let Some(lbl) = eth_found.or(wifi_found) {
                st.net_online = true;
                st.net_label = lbl;
            } else {
                st.net_online = false;
                st.net_label = "Offline".to_string();
            }
        }
    }

    if let Some(out) = cmd_out("nmcli", &["radio", "wifi"]) {
        if out.status.success() {
            st.wifi_enabled = String::from_utf8_lossy(&out.stdout).trim() == "enabled";
        }
    }
    st
}

fn apply_volume(pct: u8) {
    let frac = format!("{:.2}", pct as f32 / 100.0);
    if cmd_ok("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &frac]) {
        return;
    }
    let _ = cmd_ok(
        "pactl",
        &["set-sink-volume", "@DEFAULT_SINK@", &format!("{pct}%")],
    );
}

fn apply_toggle_mute() {
    if cmd_ok("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]) {
        return;
    }
    let _ = cmd_ok("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "toggle"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_requires_an_acknowledged_single_request() {
        let mut sent = Vec::new();
        assert!(forward_request(Some(" network "), &mut sent, &b"ok\n"[..]));
        assert_eq!(sent, b"page network\n");
        sent.clear();
        assert!(forward_request(None, &mut sent, &b"ok\n"[..]));
        assert_eq!(sent, b"focus\n");
        for bad in ["", "ok", "no\n", "ack\n"] {
            assert!(!forward_request(None, Vec::new(), bad.as_bytes()));
        }
        for page in ["welcome\npage vpn", &"x".repeat(MAX_IPC_REQUEST_BYTES)] {
            sent.clear();
            assert!(!forward_request(Some(page), &mut sent, &b"ok\n"[..]));
            assert!(sent.is_empty());
        }
    }

    #[test]
    fn a_failed_command_reports_the_error_and_then_the_real_state() {
        let (tx, rx) = crate::waker::channel();
        let state = |msg: Option<String>| format!("state {msg:?}");
        report(&tx, Err("blocked".into()), |e| e, state);
        report(&tx, Ok("on".into()), |e| e, state);
        let events: Vec<String> = rx.try_iter().collect();
        assert_eq!(events, ["blocked", "state None", "state Some(\"on\")"]);
    }

    #[test]
    fn loads_bundled_themes_and_host_info() {
        let themes = bundled_theme_choices();
        assert_eq!(themes.len(), 4);
        let host = read_host_info();
        assert!(host.cpu_cores >= 1);
        assert!(host.ram_total_gib > 0.0);
    }
}
