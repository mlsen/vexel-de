mod decorations;
mod grabs;
mod handlers;
mod input;
mod ipc;
mod state;
mod winit;

use std::env;
use std::path::PathBuf;

use clap::Parser;
use smithay::{
    reexports::{
        calloop::{generic::Generic, EventLoop, Interest, Mode, PostAction},
        wayland_server::Display,
    },
    wayland::socket::ListeningSocketSource,
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::{Theme, VexelConfig};

use crate::ipc::register_ipc_server;
use crate::state::{new_client_state, VexelState};
use crate::winit::run_winit_backend;

#[derive(Debug, Parser)]
#[command(name = "vexel-wm", about = "VEXEL DE Wayland Stacking/Snap Compositor")]
struct Cli {
    /// Path to vexel.kdl config (defaults to ~/.config/vexel/vexel.kdl or ./config/vexel.kdl)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Override theme name (e.g. slate-carbon, frosted-fluent, crisp-daylight)
    #[arg(long)]
    theme: Option<String>,

    /// Directory containing theme TOML files
    #[arg(long, default_value = "themes")]
    themes_dir: PathBuf,

    /// Do not auto-spawn vexel-shell taskbar on startup
    #[arg(long, default_value_t = false)]
    no_shell: bool,

    /// Number of simulated side-by-side outputs in nested winit mode (e.g. --outputs 2 for dual-monitor testing)
    #[arg(long, default_value_t = 1)]
    outputs: u8,
}

fn resolve_config_path(cli_path: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = cli_path {
        return Some(p);
    }
    if let Ok(home) = env::var("HOME") {
        let user_cfg = PathBuf::from(home).join(".config/vexel/vexel.kdl");
        if user_cfg.exists() {
            return Some(user_cfg);
        }
    }
    let repo_cfg = PathBuf::from("config/vexel.kdl");
    if repo_cfg.exists() {
        return Some(repo_cfg);
    }
    None
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let config_path = resolve_config_path(cli.config);
    let config = match &config_path {
        Some(path) => match VexelConfig::from_file(path) {
            Ok(cfg) => {
                info!(path = %path.display(), binds = cfg.keybinds.len(), "loaded vexel.kdl");
                cfg
            }
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to load config, falling back to defaults");
                VexelConfig::default()
            }
        },
        None => VexelConfig::default(),
    };

    let active_theme_name = cli.theme.unwrap_or_else(|| config.theme.clone());
    let theme_path = cli.themes_dir.join(format!("{active_theme_name}.toml"));
    let mut theme = Theme::from_file(&theme_path).unwrap_or_else(|e| {
        eprintln!("Failed to load theme {}: {e}", theme_path.display());
        std::process::exit(1);
    });
    if let Some(scale) = config.ui_scale {
        theme.typography.ui_scale = scale;
    }

    let mut event_loop: EventLoop<'static, VexelState> =
        EventLoop::try_new().expect("failed to create calloop event loop");
    let mut display: Display<VexelState> =
        Display::new().expect("failed to create Wayland display");

    // Bind Wayland listening socket (e.g. wayland-1).
    // IMPORTANT: Do NOT set WAYLAND_DISPLAY before winit::init()!
    let listening_socket =
        ListeningSocketSource::new_auto().expect("failed to create Wayland listening socket");
    let socket_name = listening_socket.socket_name().to_string_lossy().into_owned();

    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();

    let mut state = VexelState::new(
        &mut display,
        loop_handle.clone(),
        loop_signal,
        config_path,
        config,
        cli.themes_dir,
        theme,
        socket_name.clone(),
        !cli.no_shell,
    );

    loop_handle
        .insert_source(listening_socket, |client_stream, _, state| {
            if let Err(err) = state
                .display_handle
                .insert_client(client_stream, new_client_state())
            {
                error!(error = %err, "failed to insert Wayland client");
            }
        })
        .expect("failed to register Wayland listening socket");

    loop_handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // SAFETY: we do not drop the display while registered in calloop
                unsafe {
                    let _ = display.get_mut().dispatch_clients(state);
                }
                Ok(PostAction::Continue)
            },
        )
        .expect("failed to register Wayland display source");

    if let Err(err) = register_ipc_server(&loop_handle) {
        error!(error = %err, "failed to start IPC server");
        std::process::exit(1);
    }

    info!(
        wayland_display = %socket_name,
        theme = %state.theme.meta.name,
        scale = state.theme.typography.ui_scale,
        titlebar_px = state.theme.scaled_titlebar_height(),
        "vexel-wm ready — press Super/Alt+Enter for foot, drag titlebar to move/snap"
    );

    if let Err(err) = run_winit_backend(&mut event_loop, &mut state, cli.outputs.clamp(1, 3)) {
        error!(error = %err, "winit backend exited with error");
        std::process::exit(1);
    }
}
