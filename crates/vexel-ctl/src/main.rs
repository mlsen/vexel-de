use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use clap::{Parser, Subcommand, ValueEnum};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, SnapZone};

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
}

#[derive(Debug, Subcommand)]
enum ThemeAction {
    /// Print active theme tokens as JSON
    Get,
    /// Switch active theme (slate-carbon, frosted-fluent, crisp-daylight)
    Set { name: String },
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

    let req = IpcRequest::new(1, method);
    let payload = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{payload}").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).map_err(|e| e.to_string())?;

    serde_json::from_str::<IpcResponse>(&line).map_err(|e| format!("invalid response: {e}"))
}

fn main() {
    let cli = Cli::parse();

    let method = match cli.command {
        Command::Ping => IpcMethod::Ping,
        Command::Stats => IpcMethod::GetStats,
        Command::Reload => IpcMethod::Reload,
        Command::Theme { action } => match action {
            ThemeAction::Get => IpcMethod::GetTheme,
            ThemeAction::Set { name } => IpcMethod::SetTheme { name },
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
