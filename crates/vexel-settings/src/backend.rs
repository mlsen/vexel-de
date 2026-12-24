use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use vexel_protocol::ipc::default_socket_path;

use crate::bt_agent::{self, AgentEvent, PairControl};
use crate::bt_pair::{PairAnswer, PairPrompt};
use vexel_protocol::sys::audio::{self, AudioSnapshot};
use vexel_protocol::sys::bluetooth::{self, BluetoothSnapshot};
use vexel_protocol::sys::datetime::{self, DateTimeSnapshot};
use vexel_protocol::sys::network::{self, NetworkSnapshot};
use vexel_protocol::sys::power::{self, PowerProfile, PowerSnapshot};
use vexel_protocol::sys::tools::{self, DefaultAppSlot, DisksSnapshot, PrintersSnapshot};
use vexel_protocol::{
    IpcMethod, IpcRequest, IpcResponse, NightLightMethod, OutputInfo, OutputTransform, SystemStats,
    Theme, VexelConfig, WindowInfo,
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
    let mut stream = UnixStream::connect(&sock).map_err(|e| {
        vexel_i18n::tf(
            "settings.status.ipc_unreachable",
            &[
                ("path", &sock.display().to_string()),
                ("error", &e.to_string()),
            ],
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2000)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(2000)));

    let req = IpcRequest::new(1, method);
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{line}").map_err(|e| e.to_string())?;
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| e.to_string())?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).map_err(|e| e.to_string())?;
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

pub fn settings_socket_path() -> PathBuf {
    let dir = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(dir).join("vexel-settings.sock")
}

/// If another `vexel-settings` instance is already running, ask it to switch page
/// (if requested) and focus its window instead of opening a duplicate window.
pub fn try_forward_to_running_instance(page_arg: Option<&str>) -> bool {
    let sock = settings_socket_path();
    let Ok(mut stream) = UnixStream::connect(&sock) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let msg = match page_arg {
        Some(p) if !p.trim().is_empty() => format!("page {}\n", p.trim()),
        _ => "focus\n".to_string(),
    };
    if stream.write_all(msg.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.flush();
    let mut reader = BufReader::new(stream);
    let mut ack = String::new();
    let _ = reader.read_line(&mut ack);
    ipc_focus_settings_window();
    true
}

pub fn bind_settings_socket() -> Option<UnixListener> {
    let sock = settings_socket_path();
    let _ = fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).ok()?;
    let _ = listener.set_nonblocking(true);
    Some(listener)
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

#[derive(Debug, Clone)]
pub enum NetEvent {
    Snapshot(NetworkSnapshot, Option<String>),
    ConnectionIp4 {
        uuid: String,
        method: String,
        addr: String,
        gateway: String,
        dns: String,
    },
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
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        NetCmd::Refresh { rescan } => {
                            let snap = network::query_network_snapshot(rescan);
                            let _ = ev_tx.send(NetEvent::Snapshot(snap, None));
                        }
                        NetCmd::SetWifi(en) => match network::set_wifi_enabled(en) {
                            Ok(msg) => {
                                thread::sleep(Duration::from_millis(350));
                                let snap = network::query_network_snapshot(false);
                                let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(NetEvent::Error(e));
                            }
                        },
                        NetCmd::ConnectWifi { ssid, password } => {
                            let res = match password.as_deref() {
                                Some(pw) => network::connect_wifi_with_new_key(&ssid, pw),
                                None => network::connect_wifi(&ssid, None),
                            };
                            match res {
                                Ok(msg) => {
                                    let snap = network::query_network_snapshot(false);
                                    let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                                }
                                Err(error) => {
                                    let _ = ev_tx.send(NetEvent::WifiFailed { ssid, error });
                                }
                            }
                        }
                        NetCmd::DisconnectDevice(dev) => match network::disconnect_device(&dev) {
                            Ok(msg) => {
                                let snap = network::query_network_snapshot(false);
                                let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(NetEvent::Error(e));
                            }
                        },
                        NetCmd::ActivateConn(id) => match network::activate_connection(&id) {
                            Ok(msg) => {
                                let snap = network::query_network_snapshot(false);
                                let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(NetEvent::Error(e));
                            }
                        },
                        NetCmd::DeactivateConn(id) => match network::deactivate_connection(&id) {
                            Ok(msg) => {
                                let snap = network::query_network_snapshot(false);
                                let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(NetEvent::Error(e));
                            }
                        },
                        NetCmd::DeleteConn(id) => match network::delete_connection(&id) {
                            Ok(msg) => {
                                let snap = network::query_network_snapshot(false);
                                let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(NetEvent::Error(e));
                            }
                        },
                        NetCmd::SetAutoconnect(id, en) => {
                            match network::set_connection_autoconnect(&id, en) {
                                Ok(msg) => {
                                    let snap = network::query_network_snapshot(false);
                                    let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(NetEvent::Error(e));
                                }
                            }
                        }
                        NetCmd::LoadConnIp4(uuid) => {
                            let (method, addr, gateway, dns) = network::query_connection_ip4(&uuid);
                            let _ = ev_tx.send(NetEvent::ConnectionIp4 {
                                uuid,
                                method,
                                addr,
                                gateway,
                                dns,
                            });
                        }
                        NetCmd::SaveConnIp4 {
                            uuid,
                            manual,
                            addr,
                            gateway,
                            dns,
                        } => {
                            match network::set_connection_ip4(&uuid, manual, &addr, &gateway, &dns)
                            {
                                Ok(msg) => {
                                    let snap = network::query_network_snapshot(false);
                                    let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(NetEvent::Error(e));
                                }
                            }
                        }
                        NetCmd::ToggleHotspot {
                            enable,
                            ssid,
                            password,
                        } => match network::toggle_hotspot(enable, &ssid, &password) {
                            Ok(msg) => {
                                let snap = network::query_network_snapshot(false);
                                let _ = ev_tx.send(NetEvent::Snapshot(snap, Some(msg)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(NetEvent::Error(e));
                            }
                        },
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
                        BtCmd::SetPower(on) => match bluetooth::set_powered(on) {
                            Ok(m) => {
                                thread::sleep(Duration::from_millis(500));
                                let snap = bluetooth::query_bluetooth_snapshot();
                                let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(BtEvent::Error(e));
                            }
                        },
                        BtCmd::SetDiscoverable(on) => match bluetooth::set_discoverable(on) {
                            Ok(m) => {
                                let snap = bluetooth::query_bluetooth_snapshot();
                                let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(BtEvent::Error(e));
                            }
                        },
                        BtCmd::Connect(mac) => match bluetooth::connect_device(&mac) {
                            Ok(m) => {
                                let snap = bluetooth::query_bluetooth_snapshot();
                                let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(BtEvent::Error(e));
                            }
                        },
                        BtCmd::Disconnect(mac) => match bluetooth::disconnect_device(&mac) {
                            Ok(m) => {
                                let snap = bluetooth::query_bluetooth_snapshot();
                                let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(BtEvent::Error(e));
                            }
                        },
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
                            let snap = bluetooth::query_bluetooth_snapshot();
                            match res {
                                Ok(m) => {
                                    let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(BtEvent::Snapshot(snap, None));
                                    let _ = ev_tx.send(BtEvent::Error(e));
                                }
                            }
                        }
                        BtCmd::Trust(mac, tr) => match bluetooth::set_trusted(&mac, tr) {
                            Ok(m) => {
                                let snap = bluetooth::query_bluetooth_snapshot();
                                let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(BtEvent::Error(e));
                            }
                        },
                        BtCmd::Remove(mac) => match bluetooth::remove_device(&mac) {
                            Ok(m) => {
                                let snap = bluetooth::query_bluetooth_snapshot();
                                let _ = ev_tx.send(BtEvent::Snapshot(snap, Some(m)));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(BtEvent::Error(e));
                            }
                        },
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
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        PowerCmd::Refresh => {
                            let _ = ev_tx
                                .send(PowerEvent::Snapshot(power::query_power_snapshot(), None));
                        }
                        PowerCmd::SetProfile(p) => match power::set_power_profile(p) {
                            Ok(m) => {
                                let _ = ev_tx.send(PowerEvent::Snapshot(
                                    power::query_power_snapshot(),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(PowerEvent::Error(e));
                            }
                        },
                        PowerCmd::SetChargeLimit(bat, pct) => {
                            match power::set_charge_limit(&bat, pct) {
                                Ok(m) => {
                                    let _ = ev_tx.send(PowerEvent::Snapshot(
                                        power::query_power_snapshot(),
                                        Some(m),
                                    ));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(PowerEvent::Error(e));
                                }
                            }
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
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        ToolsCmd::RefreshApps => {
                            let _ = ev_tx
                                .send(ToolsEvent::DefaultApps(tools::query_default_apps(), None));
                        }
                        ToolsCmd::SetDefaultApp(id, mimes) => {
                            match tools::set_default_app(&id, &mimes) {
                                Ok(m) => {
                                    let _ = ev_tx.send(ToolsEvent::DefaultApps(
                                        tools::query_default_apps(),
                                        Some(m),
                                    ));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(ToolsEvent::Error(e));
                                }
                            }
                        }
                        ToolsCmd::RefreshPrinters { discover } => {
                            let _ = ev_tx.send(ToolsEvent::Printers(
                                tools::query_printers_snapshot(discover),
                                None,
                            ));
                        }
                        ToolsCmd::SetDefaultPrinter(name) => {
                            match tools::set_default_printer(&name) {
                                Ok(m) => {
                                    let _ = ev_tx.send(ToolsEvent::Printers(
                                        tools::query_printers_snapshot(false),
                                        Some(m),
                                    ));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(ToolsEvent::Error(e));
                                }
                            }
                        }
                        ToolsCmd::TestPage(name) => match tools::print_test_page(&name) {
                            Ok(m) => {
                                let _ = ev_tx.send(ToolsEvent::Printers(
                                    tools::query_printers_snapshot(false),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ToolsEvent::Error(e));
                            }
                        },
                        ToolsCmd::CancelJob(id) => match tools::cancel_print_job(&id) {
                            Ok(m) => {
                                let _ = ev_tx.send(ToolsEvent::Printers(
                                    tools::query_printers_snapshot(false),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ToolsEvent::Error(e));
                            }
                        },
                        ToolsCmd::AddPrinterUri(uri) => match tools::add_discovered_printer(&uri) {
                            Ok(m) => {
                                let _ = ev_tx.send(ToolsEvent::Printers(
                                    tools::query_printers_snapshot(false),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ToolsEvent::Error(e));
                            }
                        },
                        ToolsCmd::RefreshDisks => {
                            let _ =
                                ev_tx.send(ToolsEvent::Disks(tools::query_disks_snapshot(), None));
                            if !fs_support_sent {
                                fs_support_sent = true;
                                let _ = ev_tx
                                    .send(ToolsEvent::FsSupport(crate::disks::query_fs_support()));
                            }
                        }
                        ToolsCmd::MountPart(p) => match tools::mount_partition(&p) {
                            Ok(m) => {
                                let _ = ev_tx.send(ToolsEvent::Disks(
                                    tools::query_disks_snapshot(),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ToolsEvent::Error(e));
                            }
                        },
                        ToolsCmd::UnmountPart(p) => match tools::unmount_partition(&p) {
                            Ok(m) => {
                                let _ = ev_tx.send(ToolsEvent::Disks(
                                    tools::query_disks_snapshot(),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ToolsEvent::Error(e));
                            }
                        },
                        ToolsCmd::EjectDisk(p) => match tools::eject_disk(&p) {
                            Ok(m) => {
                                let _ = ev_tx.send(ToolsEvent::Disks(
                                    tools::query_disks_snapshot(),
                                    Some(m),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(ToolsEvent::Error(e));
                            }
                        },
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
    fn loads_bundled_themes_and_host_info() {
        let themes = bundled_theme_choices();
        assert_eq!(themes.len(), 4);
        let host = read_host_info();
        assert!(host.cpu_cores >= 1);
        assert!(host.ram_total_gib > 0.0);
    }
}
