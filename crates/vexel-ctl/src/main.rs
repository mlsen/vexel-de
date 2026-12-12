use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use clap::{Parser, Subcommand, ValueEnum};
use vexel_protocol::ipc::{default_shell_socket_path, default_socket_path};
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, SnapZone, VrrMode};

#[derive(Debug, Parser)]
#[command(name = "vexel-ctl", about = "CLI control client for VEXEL DE")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check connection to vexel-wm
    Ping,
    /// Show compositor memory (PSS) and runtime stats
    Stats,
    /// Reload active configuration and theme
    Reload,
    /// Manage themes
    Theme {
        #[command(subcommand)]
        action: ThemeAction,
    },
    /// Manage UI language and locale (i18n / l10n)
    Locale {
        #[command(subcommand)]
        action: LocaleAction,
    },
    /// Manage UI scaling
    Ui {
        #[command(subcommand)]
        action: UiAction,
    },
    /// Inspect and control windows
    Window {
        #[command(subcommand)]
        action: WindowAction,
    },
    /// Inspect and switch virtual desktops (1..9)
    Desktop {
        #[command(subcommand)]
        action: DesktopAction,
    },
    /// Inspect or cycle active XKB keyboard layout
    Layout {
        #[command(subcommand)]
        action: LayoutAction,
    },
    /// Control Night-Light color temperature (DRM Gamma-LUT)
    Nightlight {
        #[command(subcommand)]
        action: NightLightAction,
    },
    /// Configure Variable Refresh Rate (VRR / Adaptive Sync)
    Vrr { mode: CliVrrMode },
    /// Send a desktop notification toast directly to vexel-shell
    Notify {
        /// Notification title / summary
        title: String,
        /// Optional notification body text
        #[arg(default_value = "")]
        body: String,
    },
    /// Toggle the Quick Settings & Notification Center flyout
    QuickSettings,
    /// Manage the live vexel-shell process (instant UI hot-reload!)
    Shell {
        #[command(subcommand)]
        action: ShellAction,
    },
    /// Point running vexel-wm at a Cargo target directory (e.g. ./target/debug) for instant live app reloads
    DevBin {
        /// Directory containing freshly built `vexel-*` binaries (omit with --clear to reset)
        dir: Option<String>,
        /// Clear the dev binary override and return to system binaries
        #[arg(long, default_value_t = false)]
        clear: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ShellAction {
    /// Hot-restart vexel-shell without closing any open windows
    Restart {
        /// Optional explicit path to a freshly built vexel-shell binary
        #[arg(long)]
        bin: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ThemeAction {
    /// Print active theme tokens as JSON
    Get,
    /// Switch active theme (slate-carbon, frosted-fluent, crisp-daylight, catppuccin-latte, catppuccin-frappe, catppuccin-macchiato, catppuccin-mocha)
    Set { name: String },
    /// Sync active VEXEL theme to GTK3/4, Qt5/6 (qt5ct/qt6ct), and xdg-desktop-portal
    Sync {
        /// Also write GTK/Qt/gsettings configs in $XDG_CONFIG_HOME (default writes ~/.config/vexel/generated)
        #[arg(long, default_value_t = false)]
        host: bool,
        /// Optional Light/Dark override ("auto", "dark", or "light"; defaults to ~/.config/vexel/vexel.kdl)
        #[arg(long)]
        scheme: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum LocaleAction {
    /// Print active and configured locale as JSON
    Get,
    /// Switch active locale live ("auto", "en", "de", or custom locale code)
    Set { locale: String },
    /// List all available locales (built-in and external TOML catalogs)
    List,
}

#[derive(Debug, Subcommand)]
enum UiAction {
    /// Set global UI scale factor (e.g. 1.0, 1.15, 1.25, 1.4)
    Scale { factor: f32 },
}

#[derive(Debug, Subcommand)]
enum WindowAction {
    /// List open windows
    List,
    /// Focus and restore a window by ID
    Focus { id: u64 },
    /// Minimize a window by ID
    Minimize { id: u64 },
    /// Toggle focus/minimize for a window by ID (Windows taskbar click behavior)
    Toggle { id: u64 },
    /// Close a window by ID
    Close { id: u64 },
    /// Snap the focused window to a screen zone
    Snap { zone: CliSnapZone },
}

#[derive(Debug, Subcommand)]
enum DesktopAction {
    /// Show active desktop, count, and occupied desktops
    List,
    /// Switch to virtual desktop (1..9)
    Switch { desktop: u8 },
    /// Move a window by ID to a virtual desktop (1..9)
    Move { id: u64, desktop: u8 },
    /// Toggle sticky ("on all desktops") for a window by ID
    Sticky { id: u64 },
}

#[derive(Debug, Subcommand)]
enum LayoutAction {
    /// Print active XKB keyboard layout info as JSON
    Get,
    /// Cycle to the next configured XKB keyboard layout
    Switch,
}

#[derive(Debug, Subcommand)]
enum NightLightAction {
    /// Print current Night-Light & VRR state as JSON
    Get,
    /// Enable Night-Light (optional Kelvin 2500..6500)
    On {
        #[arg(long)]
        temp: Option<u32>,
    },
    /// Disable Night-Light (restore 6500K identity gamma ramp)
    Off,
    /// Set Night-Light temperature in Kelvin (2500..6500) and enable
    Temp { kelvin: u32 },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliVrrMode {
    Off,
    OnDemand,
    Always,
}

impl From<CliVrrMode> for VrrMode {
    fn from(m: CliVrrMode) -> Self {
        match m {
            CliVrrMode::Off => VrrMode::Off,
            CliVrrMode::OnDemand => VrrMode::OnDemand,
            CliVrrMode::Always => VrrMode::Always,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliSnapZone {
    Left,
    Right,
    Max,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl From<CliSnapZone> for SnapZone {
    fn from(z: CliSnapZone) -> Self {
        match z {
            CliSnapZone::Left => SnapZone::Left,
            CliSnapZone::Right => SnapZone::Right,
            CliSnapZone::Max => SnapZone::Maximize,
            CliSnapZone::TopLeft => SnapZone::TopLeft,
            CliSnapZone::TopRight => SnapZone::TopRight,
            CliSnapZone::BottomLeft => SnapZone::BottomLeft,
            CliSnapZone::BottomRight => SnapZone::BottomRight,
        }
    }
}

fn send_request(method: IpcMethod) -> Result<IpcResponse, String> {
    let socket = default_socket_path();
    let mut stream = UnixStream::connect(&socket)
        .map_err(|e| format!("could not connect to {} ({e}) — is vexel-wm running?", socket.display()))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));

    let req = IpcRequest::new(1, method);
    let payload = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{payload}").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).map_err(|e| e.to_string())?;

    serde_json::from_str::<IpcResponse>(&line).map_err(|e| format!("invalid response: {e}"))
}

fn send_shell_command(cmd: &str) -> Result<(), String> {
    let socket = default_shell_socket_path();
    let mut stream = UnixStream::connect(&socket)
        .map_err(|e| format!("could not connect to {} ({e}) — is vexel-shell running?", socket.display()))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    writeln!(stream, "{cmd}").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::Notify { title, body } => {
            let clean_title = title.replace(['\n', '\r', '|'], " ");
            let clean_body = body.replace(['\n', '\r'], " ");
            let cmd = if clean_body.is_empty() {
                format!("notify {clean_title}")
            } else {
                format!("notify {clean_title} | {clean_body}")
            };
            if let Err(msg) = send_shell_command(&cmd) {
                eprintln!("Error: {msg}");
                std::process::exit(1);
            }
            return;
        }
        Command::QuickSettings => {
            if let Err(msg) = send_shell_command("toggle_quick_settings") {
                eprintln!("Error: {msg}");
                std::process::exit(1);
            }
            return;
        }
        Command::Locale {
            action: LocaleAction::List,
        } => {
            vexel_i18n::init();
            let locales = vexel_i18n::available_locales();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "configured": vexel_i18n::configured_locale(),
                    "active": vexel_i18n::current_locale(),
                    "available": locales,
                }))
                .unwrap()
            );
            return;
        }
        Command::Theme {
            action: ThemeAction::Sync { host, scheme },
        } => {
            let theme = match send_request(IpcMethod::GetTheme) {
                Ok(resp) => {
                    if let Some(err) = resp.error {
                        eprintln!("IPC error ({}): {}", err.code, err.message);
                        std::process::exit(1);
                    }
                    match resp.result.and_then(|v| serde_json::from_value::<vexel_protocol::Theme>(v).ok()) {
                        Some(t) => t,
                        None => {
                            eprintln!("Error: invalid theme payload from vexel-wm");
                            std::process::exit(1);
                        }
                    }
                }
                Err(msg) => {
                    eprintln!("Error: {msg}");
                    std::process::exit(1);
                }
            };
            let pref = if let Some(raw) = scheme {
                vexel_protocol::ColorSchemePreference::from_kdl_str(&raw)
            } else {
                std::env::var("XDG_CONFIG_HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|c| std::path::PathBuf::from(c).join("vexel/vexel.kdl"))
                    .or_else(|| {
                        std::env::var("HOME")
                            .ok()
                            .map(|h| std::path::PathBuf::from(h).join(".config/vexel/vexel.kdl"))
                    })
                    .and_then(|p| vexel_protocol::VexelConfig::from_file(p).ok())
                    .map(|c| c.color_scheme)
                    .unwrap_or_default()
            };
            match vexel_protocol::sync_theme_with_scheme(&theme, pref, host) {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "theme": report.theme_id,
                            "color_scheme": report.scheme_preference.as_str(),
                            "appearance": report.appearance,
                            "host_applied": report.host_applied,
                            "portal_synced": report.portal_synced,
                            "written_files": report.written_files,
                        }))
                        .unwrap()
                    );
                }
                Err(msg) => {
                    eprintln!("Error: {msg}");
                    std::process::exit(1);
                }
            }
            return;
        }
        _ => {}
    }

    let method = match cli.command {
        Command::Ping => IpcMethod::Ping,
        Command::Stats => IpcMethod::GetStats,
        Command::Reload => IpcMethod::Reload,
        Command::Theme { action } => match action {
            ThemeAction::Get => IpcMethod::GetTheme,
            ThemeAction::Set { name } => IpcMethod::SetTheme { name },
            ThemeAction::Sync { .. } => unreachable!(),
        },
        Command::Locale { action } => match action {
            LocaleAction::Get => IpcMethod::GetLocale,
            LocaleAction::Set { locale } => IpcMethod::SetLocale { locale },
            LocaleAction::List => unreachable!(),
        },
        Command::Ui {
            action: UiAction::Scale { factor },
        } => IpcMethod::SetScale { scale: factor },
        Command::Window { action } => match action {
            WindowAction::List => IpcMethod::ListWindows,
            WindowAction::Focus { id } => IpcMethod::FocusWindow { id },
            WindowAction::Minimize { id } => IpcMethod::MinimizeWindow { id },
            WindowAction::Toggle { id } => IpcMethod::ToggleWindow { id },
            WindowAction::Close { id } => IpcMethod::CloseWindow { id },
            WindowAction::Snap { zone } => IpcMethod::SnapFocused { zone: zone.into() },
        },
        Command::Desktop { action } => match action {
            DesktopAction::List => IpcMethod::GetDesktops,
            DesktopAction::Switch { desktop } => IpcMethod::SwitchDesktop { desktop },
            DesktopAction::Move { id, desktop } => IpcMethod::MoveWindowToDesktop { id, desktop },
            DesktopAction::Sticky { id } => IpcMethod::ToggleWindowSticky { id },
        },
        Command::Layout { action } => match action {
            LayoutAction::Get => IpcMethod::GetKeyboardLayout,
            LayoutAction::Switch => IpcMethod::SwitchKeyboardLayout,
        },
        Command::Nightlight { action } => match action {
            NightLightAction::Get => IpcMethod::GetNightLight,
            NightLightAction::On { temp } => IpcMethod::SetNightLight {
                enabled: true,
                temp_k: temp,
            },
            NightLightAction::Off => IpcMethod::SetNightLight {
                enabled: false,
                temp_k: None,
            },
            NightLightAction::Temp { kelvin } => IpcMethod::SetNightLight {
                enabled: true,
                temp_k: Some(kelvin),
            },
        },
        Command::Vrr { mode } => IpcMethod::SetVrr { mode: mode.into() },
        Command::Shell {
            action: ShellAction::Restart { bin },
        } => IpcMethod::RestartShell { bin },
        Command::DevBin { dir, clear } => {
            if !clear && dir.is_none() {
                eprintln!("Usage: vexel-ctl dev-bin <DIR>  or  vexel-ctl dev-bin --clear");
                std::process::exit(2);
            }
            IpcMethod::SetDevBinDir {
                dir: if clear { None } else { dir },
            }
        }
        Command::Notify { .. } | Command::QuickSettings => unreachable!(),
    };

    match send_request(method) {
        Ok(resp) => {
            if let Some(err) = resp.error {
                eprintln!("IPC error ({}): {}", err.code, err.message);
                std::process::exit(1);
            }
            if let Some(val) = resp.result {
                println!("{}", serde_json::to_string_pretty(&val).unwrap());
            }
        }
        Err(msg) => {
            eprintln!("Error: {msg}");
            std::process::exit(1);
        }
    }
}
