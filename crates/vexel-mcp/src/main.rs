use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{decode_vxsh_rgba, qmp, IpcMethod, IpcRequest, IpcResponse, SnapZone};

const SUPPORTED_PROTOCOL_VERSION: &str = "2024-11-05";

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn send_wm_ipc_to(socket: &Path, method: IpcMethod) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket).map_err(|e| {
        format!(
            "could not connect to {} ({e}) — is vexel-wm running?",
            socket.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let req = IpcRequest::new(1, method);
    let payload = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{payload}").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).map_err(|e| e.to_string())?;

    let resp: IpcResponse =
        serde_json::from_str(&line).map_err(|e| format!("invalid WM IPC response: {e}"))?;
    if let Some(err) = resp.error {
        return Err(format!(
            "vexel-wm IPC error ({}): {}",
            err.code, err.message
        ));
    }
    Ok(resp.result.unwrap_or(Value::Null))
}

fn send_wm_ipc(method: IpcMethod) -> Result<Value, String> {
    let socket = default_socket_path();
    send_wm_ipc_to(&socket, method)
}

fn capture_wm_png(dest: &Path, timeout_ms: u64) -> Result<(u32, u32, Vec<u8>), String> {
    let runtime = env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/tmp".to_string());
    let dump_path =
        PathBuf::from(runtime).join(format!("vexel-mcp-shot-{}.vxsh", std::process::id()));
    let _ = fs::remove_file(&dump_path);

    let _ = send_wm_ipc(IpcMethod::CaptureScreen {
        path: dump_path.display().to_string(),
        output: None,
    })?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
    let raw = loop {
        if dump_path.exists() {
            let data =
                fs::read(&dump_path).map_err(|e| format!("failed reading capture dump: {e}"))?;
            let _ = fs::remove_file(&dump_path);
            break data;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out after {timeout_ms}ms waiting for vexel-wm frame capture"
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };

    let (width, height, rgba) = decode_vxsh_rgba(&raw)?;
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("failed writing PNG header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("failed encoding PNG data: {e}"))?;
    }

    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("failed creating parent dir: {e}"))?;
    }
    fs::write(dest, &png_bytes).map_err(|e| format!("failed writing {}: {e}", dest.display()))?;

    Ok((width, height, png_bytes))
}

fn capture_vm_png(socket: &Path, dest: &Path) -> Result<(Vec<u8>, String), String> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("failed creating parent dir: {e}"))?;
    }
    match qmp::qmp_screendump(socket, dest, "png") {
        Ok(_) => {
            let bytes = fs::read(dest)
                .map_err(|e| format!("failed reading VM PNG {}: {e}", dest.display()))?;
            Ok((bytes, "png".to_string()))
        }
        Err(_) => {
            let ppm_path = dest.with_extension("ppm");
            let _ = fs::remove_file(&ppm_path);
            qmp::qmp_screendump(socket, &ppm_path, "ppm")?;
            let ppm_bytes = fs::read(&ppm_path)
                .map_err(|e| format!("failed reading VM PPM {}: {e}", ppm_path.display()))?;
            let _ = fs::remove_file(&ppm_path);
            let (width, height, rgb) = qmp::decode_ppm_p6_rgb(&ppm_bytes)?;
            let mut png_bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| format!("failed writing PNG header: {e}"))?;
                writer
                    .write_image_data(rgb)
                    .map_err(|e| format!("failed encoding PNG pixels: {e}"))?;
            }
            fs::write(dest, &png_bytes)
                .map_err(|e| format!("failed writing {}: {e}", dest.display()))?;
            Ok((png_bytes, "ppm->png".to_string()))
        }
    }
}

fn parse_snap_zone(raw: &str) -> Result<SnapZone, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(SnapZone::Left),
        "right" => Ok(SnapZone::Right),
        "max" | "maximize" => Ok(SnapZone::Maximize),
        "top-left" | "topleft" => Ok(SnapZone::TopLeft),
        "top-right" | "topright" => Ok(SnapZone::TopRight),
        "bottom-left" | "bottomleft" => Ok(SnapZone::BottomLeft),
        "bottom-right" | "bottomright" => Ok(SnapZone::BottomRight),
        other => Err(format!("unknown snap zone: {other}")),
    }
}

fn read_vexel_logs(lines: usize, unit: Option<&str>, grep: Option<&str>) -> Result<String, String> {
    let lines_str = lines.clamp(1, 2000).to_string();
    let mut cmd = Command::new("journalctl");
    cmd.args(["--user", "--no-pager", "-n", &lines_str]);
    if let Some(u) = unit.filter(|s| !s.trim().is_empty()) {
        cmd.args(["-u", u]);
    }
    if let Some(pat) = grep.filter(|s| !s.trim().is_empty()) {
        cmd.args(["--grep", pat]);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            if !stdout.trim().is_empty() {
                return Ok(stdout);
            }
        }
        _ => {}
    }

    // Fallback to /tmp/vexel-wm.log (used in nested/VM dev sessions)
    let fallback = Path::new("/tmp/vexel-wm.log");
    if fallback.exists() {
        let content = fs::read_to_string(fallback)
            .map_err(|e| format!("failed reading {}: {e}", fallback.display()))?;
        let all: Vec<&str> = content.lines().collect();
        let start = all.len().saturating_sub(lines.clamp(1, 2000));
        let filtered: Vec<&str> = all[start..]
            .iter()
            .copied()
            .filter(|line| {
                grep.map(|pat| {
                    line.to_ascii_lowercase()
                        .contains(&pat.to_ascii_lowercase())
                })
                .unwrap_or(true)
            })
            .collect();
        return Ok(format!(
            "[source: {}]\n{}",
            fallback.display(),
            filtered.join("\n")
        ));
    }

    Err("no journalctl --user logs or /tmp/vexel-wm.log available".to_string())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "vexel_debug_dump",
            "description": "Return a full JSON debug snapshot from the running vexel-wm compositor (outputs, windows, layer surfaces, focus/MRU, desktops, theme, scale, locale, night light, PSS stats, dev_bin_dir, shell PID).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_screenshot",
            "description": "Capture a live PNG screenshot of the running vexel-wm compositor via CaptureScreen IPC. Saves to disk and optionally returns an inline image content block.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Optional destination PNG path (defaults to /tmp/vexel-mcp-screenshot.png)."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "description": "Maximum milliseconds to wait for the next compositor frame (default: 2000)."
                    },
                    "include_image": {
                        "type": "boolean",
                        "description": "Whether to attach the PNG as an inline MCP image content block (default: true)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_window_action",
            "description": "Inspect or control windows and virtual desktops in the running vexel-wm session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "focus", "minimize", "toggle", "close", "snap", "move_desktop", "toggle_sticky", "switch_desktop", "show_desktop"],
                        "description": "Window or desktop operation to execute."
                    },
                    "id": {
                        "type": "integer",
                        "description": "Window ID (required for focus, minimize, toggle, close, move_desktop, toggle_sticky)."
                    },
                    "zone": {
                        "type": "string",
                        "enum": ["left", "right", "maximize", "top-left", "top-right", "bottom-left", "bottom-right"],
                        "description": "Target snap zone (required for snap)."
                    },
                    "desktop": {
                        "type": "integer",
                        "description": "Virtual desktop index 1..9 (required for switch_desktop and move_desktop)."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_spawn",
            "description": "Spawn a command or VEXEL app inside the running vexel-wm Wayland session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Command line to spawn (e.g. 'vexel-settings', 'vexel-term')."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_hot_reload",
            "description": "Hot-reload live VEXEL DE components without closing open windows (restart vexel-shell, point WM at a Cargo target dir, or reload vexel.kdl/theme).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["shell_restart", "set_dev_bin_dir", "clear_dev_bin_dir", "reload_config"],
                        "description": "Hot-reload operation to perform."
                    },
                    "bin": {
                        "type": "string",
                        "description": "Optional explicit vexel-shell binary path for shell_restart."
                    },
                    "dir": {
                        "type": "string",
                        "description": "Cargo target directory (e.g. /path/to/vexel-de/target/debug) for set_dev_bin_dir."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_logs",
            "description": "Read recent VEXEL user session logs from journalctl --user (with automatic /tmp/vexel-wm.log fallback).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "lines": {
                        "type": "integer",
                        "description": "Number of trailing log lines to return (default: 100, max: 2000)."
                    },
                    "unit": {
                        "type": "string",
                        "description": "Optional systemd user unit filter (e.g. 'vexel-wm.service')."
                    },
                    "grep": {
                        "type": "string",
                        "description": "Optional pattern filter."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_status",
            "description": "Query the status of a running VEXEL QEMU VM via its QMP Unix socket.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "socket": {
                        "type": "string",
                        "description": "Optional explicit QMP Unix socket path (auto-detects vexel-os / vexel-de VM sockets if omitted)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_screenshot",
            "description": "Capture a PNG screenshot of a running VEXEL QEMU VM via QMP screendump (works during UEFI, Plymouth, vexel-greeter, vexel-install, and desktop).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "socket": {
                        "type": "string",
                        "description": "Optional explicit QMP Unix socket path."
                    },
                    "path": {
                        "type": "string",
                        "description": "Optional destination PNG path (defaults to /tmp/vexel-mcp-vm-screenshot.png)."
                    },
                    "include_image": {
                        "type": "boolean",
                        "description": "Whether to attach the PNG as an inline MCP image content block (default: true)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_send_key",
            "description": "Send one or more key chords (e.g. ['ret'], ['tab', 'ret'], ['ctrl-alt-f2']) to a running VEXEL QEMU VM via QMP send-key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "socket": {
                        "type": "string",
                        "description": "Optional explicit QMP Unix socket path."
                    },
                    "chords": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of key chords to send."
                    },
                    "hold_ms": {
                        "type": "integer",
                        "description": "Optional hold duration in milliseconds per chord."
                    }
                },
                "required": ["chords"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_click",
            "description": "Click (or with to_x/to_y: drag) at a pixel of a running VEXEL QEMU VM's display. Coordinates match vexel_vm_screenshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "socket": { "type": "string", "description": "Optional explicit QMP Unix socket path." },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "to_x": { "type": "integer", "description": "Drag end x (with to_y): press at x/y, move, release." },
                    "to_y": { "type": "integer" },
                    "button": { "type": "string", "description": "left (default), middle, right, back, forward." },
                    "count": { "type": "integer", "description": "Number of clicks (2 = double click)." },
                    "move_only": { "type": "boolean", "description": "Only move the pointer (hover), no click." }
                },
                "required": ["x", "y"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_scroll",
            "description": "Scroll the mouse wheel in a running VEXEL QEMU VM, optionally after moving to x/y.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "socket": { "type": "string", "description": "Optional explicit QMP Unix socket path." },
                    "steps": { "type": "integer", "description": "Wheel notches; negative = up/left." },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "horizontal": { "type": "boolean" }
                },
                "required": ["steps"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_type",
            "description": "Type literal text into a running VEXEL QEMU VM (US / US-altgr-intl layout, incl. äöüß, newline = Enter). Use vexel_vm_send_key for shortcuts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "socket": { "type": "string", "description": "Optional explicit QMP Unix socket path." },
                    "text": { "type": "string" }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        },
        {
            "name": "vexel_vm_serial",
            "description": "Read the trailing lines of a VEXEL QEMU VM's serial.log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Optional explicit serial.log, VM state dir, or qmp.sock path."
                    },
                    "lines": {
                        "type": "integer",
                        "description": "Number of trailing lines to read (default: 100)."
                    }
                },
                "additionalProperties": false
            }
        }
    ])
}

fn text_result(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn error_result(msg: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": true
    })
}

fn call_tool(name: &str, args: &Value) -> Value {
    match name {
        "vexel_debug_dump" => match send_wm_ipc(IpcMethod::DebugDump) {
            Ok(val) => text_result(serde_json::to_string_pretty(&val).unwrap_or_default()),
            Err(e) => error_result(e),
        },
        "vexel_screenshot" => {
            let dest = args
                .get("path")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/vexel-mcp-screenshot.png"));
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(2000);
            let include_image = args
                .get("include_image")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match capture_wm_png(&dest, timeout_ms) {
                Ok((width, height, png_bytes)) => {
                    let meta = serde_json::to_string_pretty(&json!({
                        "path": dest.display().to_string(),
                        "width": width,
                        "height": height,
                        "bytes": png_bytes.len(),
                    }))
                    .unwrap_or_default();
                    let mut content = vec![json!({ "type": "text", "text": meta })];
                    if include_image {
                        content.push(json!({
                            "type": "image",
                            "data": base64_encode(&png_bytes),
                            "mimeType": "image/png"
                        }));
                    }
                    json!({ "content": content, "isError": false })
                }
                Err(e) => error_result(e),
            }
        }
        "vexel_window_action" => {
            let Some(action) = args.get("action").and_then(Value::as_str) else {
                return error_result("missing required argument: action".to_string());
            };
            let method = match action {
                "list" => Ok(IpcMethod::ListWindows),
                "show_desktop" => Ok(IpcMethod::ShowDesktop),
                "focus" => args
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|id| IpcMethod::FocusWindow { id })
                    .ok_or_else(|| "missing required integer argument: id".to_string()),
                "minimize" => args
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|id| IpcMethod::MinimizeWindow { id })
                    .ok_or_else(|| "missing required integer argument: id".to_string()),
                "toggle" => args
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|id| IpcMethod::ToggleWindow { id })
                    .ok_or_else(|| "missing required integer argument: id".to_string()),
                "close" => args
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|id| IpcMethod::CloseWindow { id })
                    .ok_or_else(|| "missing required integer argument: id".to_string()),
                "toggle_sticky" => args
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|id| IpcMethod::ToggleWindowSticky { id })
                    .ok_or_else(|| "missing required integer argument: id".to_string()),
                "snap" => args
                    .get("zone")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required string argument: zone".to_string())
                    .and_then(parse_snap_zone)
                    .map(|zone| IpcMethod::SnapFocused { zone }),
                "switch_desktop" => args
                    .get("desktop")
                    .and_then(Value::as_u64)
                    .map(|d| IpcMethod::SwitchDesktop { desktop: d as u8 })
                    .ok_or_else(|| "missing required integer argument: desktop".to_string()),
                "move_desktop" => match (
                    args.get("id").and_then(Value::as_u64),
                    args.get("desktop").and_then(Value::as_u64),
                ) {
                    (Some(id), Some(d)) => Ok(IpcMethod::MoveWindowToDesktop {
                        id,
                        desktop: d as u8,
                    }),
                    _ => Err("move_desktop requires integer arguments: id and desktop".to_string()),
                },
                other => Err(format!("unknown window action: {other}")),
            };
            match method.and_then(send_wm_ipc) {
                Ok(val) => text_result(serde_json::to_string_pretty(&val).unwrap_or_default()),
                Err(e) => error_result(e),
            }
        }
        "vexel_spawn" => {
            let Some(command) = args.get("command").and_then(Value::as_str) else {
                return error_result("missing required string argument: command".to_string());
            };
            match send_wm_ipc(IpcMethod::Spawn {
                command: command.to_string(),
            }) {
                Ok(val) => text_result(serde_json::to_string_pretty(&val).unwrap_or_default()),
                Err(e) => error_result(e),
            }
        }
        "vexel_hot_reload" => {
            let Some(action) = args.get("action").and_then(Value::as_str) else {
                return error_result("missing required string argument: action".to_string());
            };
            let method = match action {
                "shell_restart" => Ok(IpcMethod::RestartShell {
                    bin: args.get("bin").and_then(Value::as_str).map(String::from),
                }),
                "set_dev_bin_dir" => args
                    .get("dir")
                    .and_then(Value::as_str)
                    .map(|d| IpcMethod::SetDevBinDir {
                        dir: Some(d.to_string()),
                    })
                    .ok_or_else(|| "set_dev_bin_dir requires string argument: dir".to_string()),
                "clear_dev_bin_dir" => Ok(IpcMethod::SetDevBinDir { dir: None }),
                "reload_config" => Ok(IpcMethod::Reload),
                other => Err(format!("unknown hot-reload action: {other}")),
            };
            match method.and_then(send_wm_ipc) {
                Ok(val) => text_result(serde_json::to_string_pretty(&val).unwrap_or_default()),
                Err(e) => error_result(e),
            }
        }
        "vexel_logs" => {
            let lines = args.get("lines").and_then(Value::as_u64).unwrap_or(100) as usize;
            let unit = args.get("unit").and_then(Value::as_str);
            let grep = args.get("grep").and_then(Value::as_str);
            match read_vexel_logs(lines, unit, grep) {
                Ok(text) => text_result(text),
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_status" => {
            let override_sock = args
                .get("socket")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            match qmp::resolve_qmp_socket(override_sock.as_deref())
                .and_then(|sock| qmp::qmp_status(&sock).map(|st| (sock, st)))
            {
                Ok((sock, status)) => text_result(
                    serde_json::to_string_pretty(&json!({
                        "socket": sock.display().to_string(),
                        "status": status,
                    }))
                    .unwrap_or_default(),
                ),
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_screenshot" => {
            let override_sock = args
                .get("socket")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let dest = args
                .get("path")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/vexel-mcp-vm-screenshot.png"));
            let include_image = args
                .get("include_image")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match qmp::resolve_qmp_socket(override_sock.as_deref()).and_then(|sock| {
                let res = capture_vm_png(&sock, &dest).or_else(|qmp_err| {
                    let png = qmp::vm_ssh_screenshot_png(&sock).map_err(|ssh_err| {
                        format!("QMP screendump failed ({qmp_err}); {ssh_err}")
                    })?;
                    std::fs::write(&dest, &png)
                        .map_err(|e| format!("failed writing {}: {e}", dest.display()))?;
                    Ok::<_, String>((png, "ssh:vexel-ctl".to_string()))
                })?;
                Ok((sock, res))
            }) {
                Ok((sock, (png_bytes, mode))) => {
                    if let Some(size) = qmp::png_dimensions(&png_bytes) {
                        qmp::store_display_size(&sock, size);
                    }
                    let meta = serde_json::to_string_pretty(&json!({
                        "socket": sock.display().to_string(),
                        "path": dest.display().to_string(),
                        "bytes": png_bytes.len(),
                        "mode": mode,
                    }))
                    .unwrap_or_default();
                    let mut content = vec![json!({ "type": "text", "text": meta })];
                    if include_image {
                        content.push(json!({
                            "type": "image",
                            "data": base64_encode(&png_bytes),
                            "mimeType": "image/png"
                        }));
                    }
                    json!({ "content": content, "isError": false })
                }
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_send_key" => {
            let override_sock = args
                .get("socket")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let hold_ms = args.get("hold_ms").and_then(Value::as_u64);
            let chords: Vec<String> = match args.get("chords").and_then(Value::as_array) {
                Some(arr) if !arr.is_empty() => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
                _ => {
                    return error_result(
                        "missing required non-empty array argument: chords".to_string(),
                    )
                }
            };
            match qmp::resolve_qmp_socket(override_sock.as_deref()).and_then(|sock| {
                for (idx, chord) in chords.iter().enumerate() {
                    qmp::qmp_send_key_chord(&sock, chord, hold_ms)?;
                    if idx + 1 < chords.len() {
                        thread::sleep(Duration::from_millis(60));
                    }
                }
                Ok(sock)
            }) {
                Ok(sock) => text_result(
                    serde_json::to_string_pretty(&json!({
                        "socket": sock.display().to_string(),
                        "sent": chords,
                    }))
                    .unwrap_or_default(),
                ),
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_click" => {
            let override_sock = args
                .get("socket")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let coord = |key: &str| args.get(key).and_then(Value::as_u64).map(|v| v as u32);
            let (Some(x), Some(y)) = (coord("x"), coord("y")) else {
                return error_result("missing required integer arguments: x, y".to_string());
            };
            let target = coord("to_x").zip(coord("to_y"));
            let move_only = args
                .get("move_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let count = args.get("count").and_then(Value::as_u64).unwrap_or(1) as u32;
            let button = args.get("button").and_then(Value::as_str).unwrap_or("left");
            let res = qmp::normalize_button(button).and_then(|button| {
                let sock = qmp::resolve_qmp_socket(override_sock.as_deref())?;
                let size = qmp::load_display_size(&sock);
                qmp::qmp_pointer_move(&sock, x, y, size)?;
                if move_only {
                    return Ok("moved");
                }
                thread::sleep(Duration::from_millis(50));
                match target {
                    Some((tx, ty)) => {
                        qmp::qmp_pointer_button(&sock, button, true)?;
                        const STEPS: u32 = 12;
                        for i in 1..=STEPS {
                            let lerp = |a: u32, b: u32| {
                                (f64::from(a)
                                    + (f64::from(b) - f64::from(a)) * f64::from(i)
                                        / f64::from(STEPS))
                                .round() as u32
                            };
                            thread::sleep(Duration::from_millis(25));
                            qmp::qmp_pointer_move(&sock, lerp(x, tx), lerp(y, ty), size)?;
                        }
                        thread::sleep(Duration::from_millis(80));
                        qmp::qmp_pointer_button(&sock, button, false)?;
                        Ok("dragged")
                    }
                    None => qmp::qmp_pointer_click(&sock, button, count).map(|_| "clicked"),
                }
            });
            match res {
                Ok(action) => text_result(format!("{action} at {x},{y}")),
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_scroll" => {
            let override_sock = args
                .get("socket")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let Some(steps) = args.get("steps").and_then(Value::as_i64) else {
                return error_result("missing required integer argument: steps".to_string());
            };
            let horizontal = args
                .get("horizontal")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let at = args
                .get("x")
                .and_then(Value::as_u64)
                .zip(args.get("y").and_then(Value::as_u64));
            let res = qmp::resolve_qmp_socket(override_sock.as_deref()).and_then(|sock| {
                if let Some((x, y)) = at {
                    qmp::qmp_pointer_move(
                        &sock,
                        x as u32,
                        y as u32,
                        qmp::load_display_size(&sock),
                    )?;
                    thread::sleep(Duration::from_millis(50));
                }
                qmp::qmp_pointer_scroll(&sock, steps.clamp(-100, 100) as i32, horizontal)
            });
            match res {
                Ok(()) => text_result(format!("scrolled {steps}")),
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_type" => {
            let override_sock = args
                .get("socket")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let Some(text) = args.get("text").and_then(Value::as_str) else {
                return error_result("missing required string argument: text".to_string());
            };
            match qmp::resolve_qmp_socket(override_sock.as_deref())
                .and_then(|sock| qmp::qmp_type_text(&sock, text))
            {
                Ok(n) => text_result(format!("typed {n} characters")),
                Err(e) => error_result(e),
            }
        }
        "vexel_vm_serial" => {
            let explicit = args.get("path").and_then(Value::as_str).map(PathBuf::from);
            let lines = args.get("lines").and_then(Value::as_u64).unwrap_or(100) as usize;
            match qmp::read_serial_log_tail(explicit.as_deref(), lines) {
                Ok((path, content)) => {
                    text_result(format!("[source: {}]\n{}", path.display(), content))
                }
                Err(e) => error_result(e),
            }
        }
        other => error_result(format!("unknown tool: {other}")),
    }
}

fn handle_jsonrpc_message(msg: &Value) -> Option<Value> {
    // Notifications (no id) require no response per JSON-RPC 2.0
    let id = msg.get("id").cloned()?;
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(SUPPORTED_PROTOCOL_VERSION);
            let version = if client_ver.is_empty() {
                SUPPORTED_PROTOCOL_VERSION
            } else {
                client_ver
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "vexel-mcp",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": tool_definitions()
            }
        })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": call_tool(tool_name, &args)
            }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("method not found: {other}")
            }
        })),
    }
}

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_jsonrpc_message(&msg),
            Err(e) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32700,
                    "message": format!("parse error: {e}")
                }
            })),
        };
        if let Some(reply) = resp {
            if let Ok(encoded) = serde_json::to_string(&reply) {
                let _ = writeln!(writer, "{encoded}");
                let _ = writer.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn mcp_initialize_and_tools_list() {
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        });
        let init_resp = handle_jsonrpc_message(&init_req).unwrap();
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "vexel-mcp");
        assert_eq!(init_resp["result"]["protocolVersion"], "2024-11-05");

        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        assert!(handle_jsonrpc_message(&notif).is_none());

        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        });
        let list_resp = handle_jsonrpc_message(&list_req).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 10);
        assert!(tools.iter().any(|t| t["name"] == "vexel_debug_dump"));
        assert!(tools.iter().any(|t| t["name"] == "vexel_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "vexel_vm_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "vexel_vm_click"));
        assert!(tools.iter().any(|t| t["name"] == "vexel_vm_type"));
    }

    #[test]
    fn mcp_unknown_tool_returns_is_error() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool", "arguments": {} }
        });
        let resp = handle_jsonrpc_message(&req).unwrap();
        assert_eq!(resp["result"]["isError"], true);
    }

    #[test]
    fn wm_ipc_roundtrip_via_mock_socket() {
        let sock_path = env::temp_dir().join(format!(
            "vexel-mcp-ipc-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: IpcRequest = serde_json::from_str(&line).unwrap();
            assert!(matches!(req.call, IpcMethod::DebugDump));
            let reply = IpcResponse::ok(req.id, json!({ "compositor": "vexel-wm", "ok": true }));
            writeln!(stream, "{}", serde_json::to_string(&reply).unwrap()).unwrap();
            stream.flush().unwrap();
        });

        let res = send_wm_ipc_to(&sock_path, IpcMethod::DebugDump).unwrap();
        assert_eq!(res["compositor"], "vexel-wm");
        assert_eq!(res["ok"], true);

        handle.join().unwrap();
        let _ = fs::remove_file(&sock_path);
    }
}
