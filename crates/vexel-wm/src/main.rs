mod autostart;
mod cursors;
mod decorations;
mod drm;
mod frame_dump;
mod grabs;
mod handlers;
mod image_capture;
mod input;
mod ipc;
mod night_light;
mod protocols;
mod screencopy;
mod signals;
mod state;
mod winit;

use std::env;
use std::path::PathBuf;

use clap::{Parser, ValueEnum};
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

use crate::drm::run_drm_backend;
use crate::ipc::register_ipc_server;
use crate::state::{new_client_state, VexelState};
use crate::winit::run_winit_backend;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BackendChoice {
    Auto,
    Winit,
    Drm,
}

#[derive(Debug, Parser)]
#[command(name = "vexel-wm", about = "VEXEL DE Wayland Stacking/Snap Compositor")]
struct Cli {
    /// Graphics backend (auto chooses winit if DISPLAY/WAYLAND_DISPLAY is set, else DRM/KMS)
    #[arg(long, value_enum, default_value_t = BackendChoice::Auto)]
    backend: BackendChoice,

    /// Path to vexel.kdl config
    #[arg(long)]
    config: Option<PathBuf>,

    /// Override theme name (catppuccin-frappe, catppuccin-macchiato, catppuccin-mocha, catppuccin-latte)
    #[arg(long)]
    theme: Option<String>,

    /// Directory containing theme TOML files
    #[arg(long)]
    themes_dir: Option<PathBuf>,

    /// Override UI & fractional output scale (e.g. --scale 1.0 or --scale 1.25)
    #[arg(long)]
    scale: Option<f32>,

    /// Do not auto-spawn vexel-shell taskbar on startup
    #[arg(long, default_value_t = false)]
    no_shell: bool,

    /// Run in greetd greeter kiosk mode: spawn CMD without vexel-shell, session daemons,
    /// or user keybinds, and exit cleanly as soon as CMD terminates.
    #[arg(long, value_name = "CMD")]
    greeter: Option<String>,

    /// Number of simulated side-by-side outputs in nested winit mode (e.g. --outputs 2)
    #[arg(long, default_value_t = 1)]
    outputs: u8,
}

fn exe_share_dir() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent()?.parent().map(|root| root.join("share/vexel")))
}

fn resolve_themes_dir(cli_dir: Option<PathBuf>) -> PathBuf {
    if let Some(d) = cli_dir {
        return d;
    }
    if let Ok(dir) = env::var("VEXEL_THEMES_DIR") {
        let p = PathBuf::from(dir);
        if p.exists() {
            return p;
        }
    }
    let local = PathBuf::from("themes");
    if local.exists() {
        return local;
    }
    if let Some(share) = exe_share_dir() {
        let share_themes = share.join("themes");
        if share_themes.exists() {
            return share_themes;
        }
    }
    PathBuf::from("/usr/share/vexel/themes")
}

fn choose_backend(choice: BackendChoice) -> BackendChoice {
    match choice {
        BackendChoice::Auto => {
            let has_host_display =
                env::var_os("DISPLAY").is_some() || env::var_os("WAYLAND_DISPLAY").is_some();
            if has_host_display {
                BackendChoice::Winit
            } else {
                BackendChoice::Drm
            }
        }
        other => other,
    }
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let backend = choose_backend(cli.backend);
    // `--config` pins one file; otherwise defaults + system + user config are layered.
    let config_path = cli.config;
    let themes_dir = resolve_themes_dir(cli.themes_dir);

    let mut config = state::session::load_vexel_config(config_path.as_deref(), &themes_dir)
        .unwrap_or_else(|err| {
            if config_path.is_some() {
                warn!(error = %err, "failed to load config, falling back to defaults");
                return VexelConfig::default();
            }
            // Only the user's file is broken: keep the system layer underneath it (the
            // distribution's keyboard layout, theme, autostart) instead of dropping to
            // the bare built-in defaults.
            warn!(error = %err, "failed to load the user config, using the system defaults");
            VexelConfig::load_layered().base
        });

    vexel_i18n::init_with_config(config.locale.as_deref());
    info!(locale = %vexel_i18n::current_locale(), "initialized i18n locale");

    let cli_scale_override = cli
        .scale
        .filter(|s| s.is_finite() && (0.5..=3.0).contains(s));
    if let Some(scale) = cli_scale_override {
        config.ui_scale = Some(scale);
    }

    let active_theme_name = cli.theme.unwrap_or_else(|| config.theme.clone());
    let theme_path = themes_dir.join(format!("{active_theme_name}.toml"));
    // A theme named in vexel.kdl that is missing or broken (removed by an update, typo)
    // must not keep the session from starting: that is a login loop with no desktop to
    // fix the config from. Fall back to the built-in default theme.
    let mut theme = Theme::from_file(&theme_path)
        .or_else(|e| {
            let fallback = VexelConfig::default().theme;
            warn!(
                theme = %theme_path.display(),
                error = %e,
                fallback = %fallback,
                "failed to load the configured theme, using the default theme"
            );
            Theme::from_file(themes_dir.join(format!("{fallback}.toml")))
        })
        .unwrap_or_else(|e| {
            eprintln!(
                "Failed to load theme {} and the default theme from {}: {e}",
                theme_path.display(),
                themes_dir.display()
            );
            std::process::exit(1);
        });
    config.apply_to_theme(&mut theme);

    let mut event_loop: EventLoop<'static, VexelState> =
        EventLoop::try_new().expect("failed to create calloop event loop");
    let mut display: Display<VexelState> =
        Display::new().expect("failed to create Wayland display");

    // IMPORTANT: Do NOT set WAYLAND_DISPLAY before backend initialization!
    let listening_socket =
        ListeningSocketSource::new_auto().expect("failed to create Wayland listening socket");
    let socket_name = listening_socket
        .socket_name()
        .to_string_lossy()
        .into_owned();

    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();

    let greeter_cmd = cli
        .greeter
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let apply_host_theme_sync = greeter_cmd.is_none()
        && (matches!(backend, BackendChoice::Drm)
            || env::var("VEXEL_THEME_SYNC").as_deref() == Ok("1"));
    let session_backend_name = if matches!(backend, BackendChoice::Drm) {
        "drm"
    } else {
        "winit"
    };
    env::set_var("VEXEL_SESSION_BACKEND", session_backend_name);

    let mut state = VexelState::new(
        &mut display,
        loop_handle.clone(),
        loop_signal,
        config_path,
        config,
        themes_dir,
        theme,
        socket_name.clone(),
        !cli.no_shell && greeter_cmd.is_none(),
        apply_host_theme_sync,
        greeter_cmd,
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
    signals::install_or_warn(&loop_handle);

    info!(
        backend = ?backend,
        wayland_display = %socket_name,
        theme = %state.theme.meta.name,
        scale = state.theme.typography.ui_scale,
        greeter = state.is_greeter_mode(),
        "starting vexel-wm"
    );

    let res = match backend {
        BackendChoice::Winit | BackendChoice::Auto => {
            run_winit_backend(&mut event_loop, &mut state, cli.outputs.clamp(1, 3))
        }
        BackendChoice::Drm => {
            run_drm_backend(&mut event_loop, &mut state, cli_scale_override.is_some())
        }
    };

    if let Err(err) = res {
        error!(error = %err, "vexel-wm backend exited with error");
        std::process::exit(1);
    }
}
