use std::env;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use vexel_protocol::ipc::{default_shell_socket_path, default_socket_path};
use vexel_protocol::{decode_vxsh_rgba, IpcMethod, IpcRequest, IpcResponse, SnapZone, VrrMode};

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
    /// List connected outputs (resolution, scale, position, refresh rate)
    Outputs,
    /// Spawn a command inside the running VEXEL Wayland session
    Spawn {
        /// Command string to execute (passed to vexel-wm's launcher)
        #[arg(required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Capture a compositor screenshot directly to a PNG file (headless/CLI-friendly)
    Screenshot {
        /// Destination PNG path (defaults to /tmp/vexel-screenshot-<pid>.png)
        path: Option<PathBuf>,
        /// Maximum time in milliseconds to wait for the next compositor frame
        #[arg(long, default_value_t = 2000)]
        timeout_ms: u64,
    },
    /// Debugging and state inspection helpers
    Debug {
        #[command(subcommand)]
        action: DebugAction,
    },
    /// Inspect and control a running VEXEL QEMU VM via its QMP debug socket
    Vm {
        /// Explicit path to a QEMU QMP Unix socket (defaults to auto-detecting vexel-os / vexel-de VM)
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: VmAction,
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
enum DebugAction {
    /// Print a full JSON snapshot of compositor state (outputs, windows, layers, theme, stats)
    Dump,
}

#[derive(Debug, Subcommand)]
enum VmAction {
    /// Query QEMU VM execution status (running/paused)
    Status,
    /// Capture the VM display framebuffer to a PNG file via QMP screendump
    Screenshot {
        /// Destination PNG path (defaults to /tmp/vexel-vm-screenshot-<pid>.png)
        path: Option<PathBuf>,
    },
    /// Send one or more key chords to the VM (e.g. "ret", "tab", "ctrl-alt-f2")
    Key {
        #[arg(required = true, num_args = 1..)]
        chords: Vec<String>,
        /// Hold duration in milliseconds per chord
        #[arg(long)]
        hold_ms: Option<u64>,
    },
    /// Press and hold keys (released by `vm key-up`), e.g. `vm key-down alt` then `vm key tab`
    KeyDown {
        #[arg(required = true, num_args = 1..)]
        keys: Vec<String>,
    },
    /// Release keys pressed with `vm key-down`
    KeyUp {
        #[arg(required = true, num_args = 1..)]
        keys: Vec<String>,
    },
    /// Move the pointer to pixel (X, Y) of the VM display
    Move {
        x: u32,
        y: u32,
        #[command(flatten)]
        size: VmSizeArg,
    },
    /// Click at pixel (X, Y) of the VM display (coordinates as in `vm screenshot`)
    Click {
        x: u32,
        y: u32,
        /// left, middle, right, back or forward
        #[arg(long, default_value = "left")]
        button: String,
        /// Number of clicks (2 = double click)
        #[arg(long, default_value_t = 1)]
        count: u32,
        #[command(flatten)]
        size: VmSizeArg,
    },
    /// Press at (X1, Y1), move to (X2, Y2) in steps and release (window drags, snapping, selections)
    Drag {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        #[arg(long, default_value = "left")]
        button: String,
        /// Intermediate pointer positions between start and end
        #[arg(long, default_value_t = 12)]
        steps: u32,
        #[command(flatten)]
        size: VmSizeArg,
    },
    /// Scroll the wheel by STEPS notches (negative = up/left), optionally at (X, Y) first
    Scroll {
        #[arg(allow_hyphen_values = true)]
        steps: i32,
        #[arg(long)]
        at: Option<String>,
        /// Scroll horizontally instead of vertically
        #[arg(long, default_value_t = false)]
        horizontal: bool,
        #[command(flatten)]
        size: VmSizeArg,
    },
    /// Type literal text (US / US-altgr-intl layout; \n = Enter); use `vm key` for shortcuts
    Type {
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Run a command (or a shell) in the VM over SSH as the session user, using the runner's key
    Ssh {
        /// Guest user
        #[arg(long, default_value = "ml")]
        user: String,
        /// Command and arguments to run in the guest (omit for an interactive shell)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Print the trailing lines of the VM's serial console log
    Serial {
        /// Number of lines to show from the end of serial.log
        #[arg(long, default_value_t = 80)]
        lines: usize,
    },
}

#[derive(Debug, clap::Args)]
struct VmSizeArg {
    /// Guest display size WIDTHxHEIGHT (default: size seen by the last `vm screenshot`, else 2560x1440)
    #[arg(long)]
    size: Option<String>,
}

impl VmSizeArg {
    fn resolve(&self, socket: &Path) -> Result<(u32, u32), String> {
        match &self.size {
            Some(raw) => vexel_protocol::qmp::parse_size(raw)
                .ok_or_else(|| format!("invalid --size {raw:?}, expected e.g. 2560x1440")),
            None => Ok(vexel_protocol::qmp::load_display_size(socket)),
        }
    }
}

fn parse_point(raw: &str) -> Result<(u32, u32), String> {
    let (x, y) = raw
        .split_once([',', 'x'])
        .ok_or_else(|| format!("invalid point {raw:?}, expected X,Y"))?;
    Ok((
        x.trim()
            .parse()
            .map_err(|_| format!("invalid x in {raw:?}"))?,
        y.trim()
            .parse()
            .map_err(|_| format!("invalid y in {raw:?}"))?,
    ))
}

fn print_json(value: serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(&value).unwrap());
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
    /// Switch active theme (catppuccin-frappe, catppuccin-macchiato, catppuccin-mocha, catppuccin-latte)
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
    let mut stream = UnixStream::connect(&socket).map_err(|e| {
        format!(
            "could not connect to {} ({e}) — is vexel-wm running?",
            socket.display()
        )
    })?;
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
    let mut stream = UnixStream::connect(&socket).map_err(|e| {
        format!(
            "could not connect to {} ({e}) — is vexel-shell running?",
            socket.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    writeln!(stream, "{cmd}").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

fn capture_screenshot_png(dest: &Path, timeout_ms: u64) -> Result<(u32, u32, u64), String> {
    let runtime = env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/tmp".to_string());
    let dump_path =
        PathBuf::from(runtime).join(format!("vexel-ctl-shot-{}.vxsh", std::process::id()));
    let _ = fs::remove_file(&dump_path);

    let resp = send_request(IpcMethod::CaptureScreen {
        path: dump_path.display().to_string(),
        output: None,
    })?;
    if let Some(err) = resp.error {
        return Err(format!("IPC error ({}): {}", err.code, err.message));
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
    let raw = loop {
        if dump_path.exists() {
            let data =
                fs::read(&dump_path).map_err(|e| format!("failed to read capture dump: {e}"))?;
            let _ = fs::remove_file(&dump_path);
            break data;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out after {timeout_ms}ms waiting for vexel-wm to capture a frame"
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };

    let (width, height, rgba) = decode_vxsh_rgba(&raw)?;
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create directory: {e}"))?;
    }
    let file =
        fs::File::create(dest).map_err(|e| format!("failed to create {}: {e}", dest.display()))?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| format!("failed to write PNG header: {e}"))?;
    png_writer
        .write_image_data(rgba)
        .map_err(|e| format!("failed to encode PNG pixels: {e}"))?;
    drop(png_writer);

    let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    Ok((width, height, bytes))
}

fn capture_vm_screenshot_png(socket: &Path, dest: &Path) -> Result<(u64, String), String> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("failed creating directory: {e}"))?;
    }
    match vexel_protocol::qmp::qmp_screendump(socket, dest, "png") {
        Ok(_) => {
            let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
            Ok((bytes, "png".to_string()))
        }
        Err(_) => {
            // Fallback for older QEMU builds without direct PNG screendump: capture P6 PPM and encode PNG
            let ppm_path = dest.with_extension("ppm");
            let _ = fs::remove_file(&ppm_path);
            vexel_protocol::qmp::qmp_screendump(socket, &ppm_path, "ppm")?;
            let ppm_bytes =
                fs::read(&ppm_path).map_err(|e| format!("failed reading PPM screendump: {e}"))?;
            let _ = fs::remove_file(&ppm_path);
            let (width, height, rgb) = vexel_protocol::qmp::decode_ppm_p6_rgb(&ppm_bytes)?;
            let file = fs::File::create(dest)
                .map_err(|e| format!("failed creating {}: {e}", dest.display()))?;
            let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut png_writer = encoder
                .write_header()
                .map_err(|e| format!("failed writing PNG header: {e}"))?;
            png_writer
                .write_image_data(rgb)
                .map_err(|e| format!("failed encoding PNG pixels: {e}"))?;
            drop(png_writer);
            let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
            Ok((bytes, "ppm->png".to_string()))
        }
    }
}

fn handle_vm_command(socket: Option<PathBuf>, action: VmAction) -> Result<(), String> {
    match action {
        VmAction::Serial { lines } => {
            let (path, tail) = vexel_protocol::qmp::read_serial_log_tail(socket.as_deref(), lines)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "path": path.display().to_string(),
                    "lines": lines,
                    "content": tail,
                }))
                .unwrap()
            );
            Ok(())
        }
        VmAction::Status => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let status = vexel_protocol::qmp::qmp_status(&sock)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "socket": sock.display().to_string(),
                    "status": status,
                }))
                .unwrap()
            );
            Ok(())
        }
        VmAction::Screenshot { path } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let dest = path.unwrap_or_else(|| {
                PathBuf::from(format!(
                    "/tmp/vexel-vm-screenshot-{}.png",
                    std::process::id()
                ))
            });
            let (bytes, mode) = match capture_vm_screenshot_png(&sock, &dest) {
                Ok(res) => res,
                Err(qmp_err) => {
                    let png =
                        vexel_protocol::qmp::vm_ssh_screenshot_png(&sock).map_err(|ssh_err| {
                            format!("QMP screendump failed ({qmp_err}); {ssh_err}")
                        })?;
                    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
                        fs::create_dir_all(parent)
                            .map_err(|e| format!("failed creating directory: {e}"))?;
                    }
                    fs::write(&dest, &png)
                        .map_err(|e| format!("failed writing {}: {e}", dest.display()))?;
                    (png.len() as u64, "ssh:vexel-ctl".to_string())
                }
            };
            let size = fs::read(&dest)
                .ok()
                .and_then(|png| vexel_protocol::qmp::png_dimensions(&png));
            if let Some(size) = size {
                vexel_protocol::qmp::store_display_size(&sock, size);
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "socket": sock.display().to_string(),
                    "path": dest.display().to_string(),
                    "bytes": bytes,
                    "mode": mode,
                    "width": size.map(|s| s.0),
                    "height": size.map(|s| s.1),
                }))
                .unwrap()
            );
            Ok(())
        }
        VmAction::KeyDown { keys } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            vexel_protocol::qmp::qmp_key_event(&sock, &keys, true)?;
            print_json(serde_json::json!({ "pressed": keys }));
            Ok(())
        }
        VmAction::KeyUp { keys } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            vexel_protocol::qmp::qmp_key_event(&sock, &keys, false)?;
            print_json(serde_json::json!({ "released": keys }));
            Ok(())
        }
        VmAction::Move { x, y, size } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let size = size.resolve(&sock)?;
            vexel_protocol::qmp::qmp_pointer_move(&sock, x, y, size)?;
            print_json(serde_json::json!({ "moved": [x, y], "display": [size.0, size.1] }));
            Ok(())
        }
        VmAction::Click {
            x,
            y,
            button,
            count,
            size,
        } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let size = size.resolve(&sock)?;
            let button = vexel_protocol::qmp::normalize_button(&button)?;
            vexel_protocol::qmp::qmp_pointer_move(&sock, x, y, size)?;
            thread::sleep(Duration::from_millis(50));
            vexel_protocol::qmp::qmp_pointer_click(&sock, button, count)?;
            print_json(serde_json::json!({
                "clicked": [x, y],
                "button": button,
                "count": count,
                "display": [size.0, size.1],
            }));
            Ok(())
        }
        VmAction::Drag {
            x1,
            y1,
            x2,
            y2,
            button,
            steps,
            size,
        } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let size = size.resolve(&sock)?;
            let button = vexel_protocol::qmp::normalize_button(&button)?;
            vexel_protocol::qmp::qmp_pointer_move(&sock, x1, y1, size)?;
            thread::sleep(Duration::from_millis(50));
            vexel_protocol::qmp::qmp_pointer_button(&sock, button, true)?;
            let steps = steps.max(1);
            for i in 1..=steps {
                let lerp = |a: u32, b: u32| {
                    (f64::from(a) + (f64::from(b) - f64::from(a)) * f64::from(i) / f64::from(steps))
                        .round() as u32
                };
                thread::sleep(Duration::from_millis(25));
                vexel_protocol::qmp::qmp_pointer_move(&sock, lerp(x1, x2), lerp(y1, y2), size)?;
            }
            thread::sleep(Duration::from_millis(80));
            vexel_protocol::qmp::qmp_pointer_button(&sock, button, false)?;
            print_json(serde_json::json!({
                "dragged": [[x1, y1], [x2, y2]],
                "button": button,
                "display": [size.0, size.1],
            }));
            Ok(())
        }
        VmAction::Scroll {
            steps,
            at,
            horizontal,
            size,
        } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            if let Some(raw) = at {
                let (x, y) = parse_point(&raw)?;
                vexel_protocol::qmp::qmp_pointer_move(&sock, x, y, size.resolve(&sock)?)?;
                thread::sleep(Duration::from_millis(50));
            }
            vexel_protocol::qmp::qmp_pointer_scroll(&sock, steps, horizontal)?;
            print_json(serde_json::json!({ "scrolled": steps, "horizontal": horizontal }));
            Ok(())
        }
        VmAction::Type { text } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let text = text.join(" ").replace("\\n", "\n");
            let typed = vexel_protocol::qmp::qmp_type_text(&sock, &text)?;
            print_json(serde_json::json!({ "typed_chars": typed }));
            Ok(())
        }
        VmAction::Ssh { user, command } => {
            use std::os::unix::process::CommandExt;
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            let err = vexel_protocol::qmp::vm_ssh_command(&sock, &user)?
                .args(&command)
                .exec();
            Err(format!("failed to exec ssh: {err}"))
        }
        VmAction::Key { chords, hold_ms } => {
            let sock = vexel_protocol::qmp::resolve_qmp_socket(socket.as_deref())?;
            for (idx, chord) in chords.iter().enumerate() {
                vexel_protocol::qmp::qmp_send_key_chord(&sock, chord, hold_ms)?;
                if idx + 1 < chords.len() {
                    thread::sleep(Duration::from_millis(60));
                }
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "socket": sock.display().to_string(),
                    "sent": chords,
                }))
                .unwrap()
            );
            Ok(())
        }
    }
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
        Command::Screenshot { path, timeout_ms } => {
            let dest = path.unwrap_or_else(|| {
                PathBuf::from(format!("/tmp/vexel-screenshot-{}.png", std::process::id()))
            });
            match capture_screenshot_png(&dest, timeout_ms) {
                Ok((width, height, bytes)) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "path": dest.display().to_string(),
                            "width": width,
                            "height": height,
                            "bytes": bytes,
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
        Command::Vm { socket, action } => {
            if let Err(msg) = handle_vm_command(socket, action) {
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
                    match resp
                        .result
                        .and_then(|v| serde_json::from_value::<vexel_protocol::Theme>(v).ok())
                    {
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
                vexel_protocol::VexelConfig::load_layered()
                    .config
                    .color_scheme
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
        Command::Outputs => IpcMethod::ListOutputs,
        Command::Spawn { command } => IpcMethod::Spawn {
            command: command.join(" "),
        },
        Command::Debug {
            action: DebugAction::Dump,
        } => IpcMethod::DebugDump,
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
        Command::Notify { .. }
        | Command::QuickSettings
        | Command::Screenshot { .. }
        | Command::Vm { .. } => {
            unreachable!()
        }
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
