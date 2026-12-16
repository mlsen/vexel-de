use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

fn xdg_cache_home() -> PathBuf {
    if let Ok(dir) = env::var("XDG_CACHE_HOME") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".cache");
        }
    }
    PathBuf::from("/tmp")
}

/// Candidate QMP Unix sockets in priority order (`VEXEL_VM_QMP_SOCKET`, `vexel-os`, `vexel-de`).
pub fn default_qmp_socket_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(explicit) = env::var("VEXEL_VM_QMP_SOCKET") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
    let cache = xdg_cache_home();
    out.push(cache.join("vexel-os/install-vm/qmp.sock"));
    out.push(cache.join("vexel-de/vm/qmp.sock"));
    out
}

/// Resolve an active QMP socket path (either explicit override or first existing candidate).
pub fn resolve_qmp_socket(override_path: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = override_path {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("QMP socket not found at {}", p.display()));
    }
    let candidates = default_qmp_socket_candidates();
    for path in &candidates {
        if path.exists() {
            return Ok(path.clone());
        }
    }
    let checked = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "no running VEXEL QEMU QMP socket found (checked: {checked})"
    ))
}

fn read_qmp_response(reader: &mut BufReader<UnixStream>) -> Result<Value, String> {
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("failed reading QMP response: {e}"))?;
        if n == 0 {
            return Err("QMP socket closed unexpectedly".to_string());
        }
        let val: Value = serde_json::from_str(line.trim())
            .map_err(|e| format!("invalid QMP JSON ({e}): {}", line.trim()))?;
        if val.get("event").is_some() {
            continue;
        }
        if let Some(err) = val.get("error") {
            let class = err.get("class").and_then(Value::as_str).unwrap_or("Error");
            let desc = err
                .get("desc")
                .and_then(Value::as_str)
                .unwrap_or("unknown QMP error");
            return Err(format!("QMP {class}: {desc}"));
        }
        if let Some(ret) = val.get("return") {
            return Ok(ret.clone());
        }
    }
}

/// Execute a single QMP command against a running QEMU Unix socket.
pub fn qmp_execute(
    socket: &Path,
    command: &str,
    arguments: Option<Value>,
) -> Result<Value, String> {
    let stream = UnixStream::connect(socket)
        .map_err(|e| format!("could not connect to QMP socket {} ({e})", socket.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("failed to clone QMP stream: {e}"))?;
    let mut reader = BufReader::new(stream);

    // 1. Read greeting banner: {"QMP": {...}}
    let mut banner = String::new();
    let n = reader
        .read_line(&mut banner)
        .map_err(|e| format!("failed reading QMP greeting: {e}"))?;
    if n == 0 {
        return Err("QMP socket closed before greeting".to_string());
    }
    let greeting: Value = serde_json::from_str(banner.trim())
        .map_err(|e| format!("invalid QMP greeting JSON: {e}"))?;
    if greeting.get("QMP").is_none() {
        return Err(format!("unexpected QMP greeting: {}", banner.trim()));
    }

    // 2. Negotiate capabilities
    writeln!(writer, r#"{{"execute":"qmp_capabilities"}}"#)
        .map_err(|e| format!("failed writing qmp_capabilities: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("failed flushing qmp_capabilities: {e}"))?;
    let _ = read_qmp_response(&mut reader)?;

    // 3. Execute requested command
    let req = match arguments {
        Some(args) => json!({ "execute": command, "arguments": args }),
        None => json!({ "execute": command }),
    };
    let payload = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(writer, "{payload}").map_err(|e| format!("failed writing QMP command: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("failed flushing QMP command: {e}"))?;

    read_qmp_response(&mut reader)
}

/// Query QEMU VM run status (`query-status`).
pub fn qmp_status(socket: &Path) -> Result<Value, String> {
    qmp_execute(socket, "query-status", None)
}

/// Normalize a human-friendly key token into a QEMU QKeyCode name.
pub fn normalize_qcode(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => "ret".to_string(),
        "space" => "spc".to_string(),
        "escape" => "esc".to_string(),
        "super" | "meta" | "win" => "meta_l".to_string(),
        "del" => "delete".to_string(),
        "bs" => "backspace".to_string(),
        "pgup" | "pageup" => "pgup".to_string(),
        "pgdn" | "pagedown" => "pgdn".to_string(),
        "minus" | "-" => "minus".to_string(),
        "equal" | "=" => "equal".to_string(),
        "slash" | "/" => "slash".to_string(),
        "dot" | "." => "dot".to_string(),
        other => other.to_string(),
    }
}

/// Parse a chord string like `"ctrl-alt-f2"` or `"ret"` into normalized QEMU QKeyCodes.
pub fn parse_key_chord(chord: &str) -> Result<Vec<String>, String> {
    let trimmed = chord.trim();
    if trimmed.is_empty() {
        return Err("empty key chord".to_string());
    }
    if trimmed == "-" {
        return Ok(vec!["minus".to_string()]);
    }
    let keys: Vec<String> = trimmed
        .split('-')
        .filter(|s| !s.trim().is_empty())
        .map(normalize_qcode)
        .collect();
    if keys.is_empty() {
        return Err(format!("invalid key chord: {chord}"));
    }
    Ok(keys)
}

/// Send a key or chord (e.g. `"ret"`, `"tab"`, `"ctrl-alt-f2"`) via QMP `send-key`.
pub fn qmp_send_key_chord(
    socket: &Path,
    chord: &str,
    hold_time_ms: Option<u64>,
) -> Result<Value, String> {
    let qcodes = parse_key_chord(chord)?;
    let keys: Vec<Value> = qcodes
        .into_iter()
        .map(|k| json!({ "type": "qcode", "data": k }))
        .collect();
    let mut args = json!({ "keys": keys });
    if let Some(ms) = hold_time_ms {
        args["hold-time"] = json!(ms);
    }
    qmp_execute(socket, "send-key", Some(args))
}

/// Upper bound of QEMU's absolute pointer axes (`INPUT_EVENT_ABS_MAX`).
pub const QMP_ABS_MAX: u32 = 0x7fff;

/// Fallback guest display size when no screenshot has recorded the real one yet.
pub const DEFAULT_DISPLAY_SIZE: (u32, u32) = (2560, 1440);

/// Map a pixel coordinate on an axis of `extent` pixels onto QEMU's absolute axis range.
pub fn scale_abs(value: u32, extent: u32) -> u32 {
    if extent <= 1 {
        return 0;
    }
    let clamped = u64::from(value.min(extent - 1));
    (clamped * u64::from(QMP_ABS_MAX) / u64::from(extent - 1)) as u32
}

/// Pointer buttons accepted by QMP `input-send-event`.
pub fn normalize_button(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" | "l" | "1" => Ok("left"),
        "middle" | "m" | "2" => Ok("middle"),
        "right" | "r" | "3" => Ok("right"),
        "back" | "side" => Ok("side"),
        "forward" | "extra" => Ok("extra"),
        other => Err(format!(
            "unknown mouse button: {other} (left, middle, right, back, forward)"
        )),
    }
}

fn send_input_events(socket: &Path, events: Vec<Value>) -> Result<Value, String> {
    qmp_execute(
        socket,
        "input-send-event",
        Some(json!({ "events": events })),
    )
}

/// Move the absolute pointer (virtio/usb tablet) to pixel `(x, y)` of a `size` display.
pub fn qmp_pointer_move(socket: &Path, x: u32, y: u32, size: (u32, u32)) -> Result<(), String> {
    send_input_events(
        socket,
        vec![
            json!({ "type": "abs", "data": { "axis": "x", "value": scale_abs(x, size.0) } }),
            json!({ "type": "abs", "data": { "axis": "y", "value": scale_abs(y, size.1) } }),
        ],
    )
    .map(|_| ())
}

/// Press or release a pointer button (`left`, `middle`, `right`, `side`, `extra`, `wheel-*`).
pub fn qmp_pointer_button(socket: &Path, button: &str, down: bool) -> Result<(), String> {
    send_input_events(
        socket,
        vec![json!({ "type": "btn", "data": { "button": button, "down": down } })],
    )
    .map(|_| ())
}

/// Press and release `button` `count` times. Down and up go out as separate QMP
/// commands: in one batch they share a SYN frame and libinput may drop the click.
pub fn qmp_pointer_click(socket: &Path, button: &str, count: u32) -> Result<(), String> {
    for i in 0..count.max(1) {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(60));
        }
        qmp_pointer_button(socket, button, true)?;
        std::thread::sleep(Duration::from_millis(40));
        qmp_pointer_button(socket, button, false)?;
    }
    Ok(())
}

/// Scroll `steps` wheel notches; negative is up/left, positive down/right.
pub fn qmp_pointer_scroll(socket: &Path, steps: i32, horizontal: bool) -> Result<(), String> {
    let button = match (horizontal, steps < 0) {
        (false, true) => "wheel-up",
        (false, false) => "wheel-down",
        (true, true) => "wheel-left",
        (true, false) => "wheel-right",
    };
    for _ in 0..steps.unsigned_abs() {
        qmp_pointer_button(socket, button, true)?;
        qmp_pointer_button(socket, button, false)?;
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

/// Press (`down = true`) or release keys without the automatic release of `send-key`,
/// e.g. hold Alt across several Tab presses.
pub fn qmp_key_event(socket: &Path, keys: &[String], down: bool) -> Result<(), String> {
    for key in keys {
        let qcode = normalize_qcode(key);
        send_input_events(
            socket,
            vec![
                json!({ "type": "key", "data": { "down": down, "key": { "type": "qcode", "data": qcode } } }),
            ],
        )?;
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Translate one character into QEMU QKeyCodes for a US / US-altgr-intl guest layout.
pub fn char_to_qcodes(c: char) -> Option<Vec<&'static str>> {
    const LETTERS: [&str; 26] = [
        "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r",
        "s", "t", "u", "v", "w", "x", "y", "z",
    ];
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    let plain = |k: &'static str| Some(vec![k]);
    let shift = |k: &'static str| Some(vec!["shift", k]);
    let altgr = |k: &'static str| Some(vec!["alt_r", k]);
    let altgr_shift = |k: &'static str| Some(vec!["alt_r", "shift", k]);
    match c {
        'a'..='z' => plain(LETTERS[(c as u8 - b'a') as usize]),
        'A'..='Z' => shift(LETTERS[(c as u8 - b'A') as usize]),
        '0'..='9' => plain(DIGITS[(c as u8 - b'0') as usize]),
        ' ' => plain("spc"),
        '\n' => plain("ret"),
        '\t' => plain("tab"),
        '-' => plain("minus"),
        '_' => shift("minus"),
        '=' => plain("equal"),
        '+' => shift("equal"),
        '[' => plain("bracket_left"),
        '{' => shift("bracket_left"),
        ']' => plain("bracket_right"),
        '}' => shift("bracket_right"),
        '\\' => plain("backslash"),
        '|' => shift("backslash"),
        ';' => plain("semicolon"),
        ':' => shift("semicolon"),
        '\'' => plain("apostrophe"),
        '"' => shift("apostrophe"),
        '`' => plain("grave_accent"),
        '~' => shift("grave_accent"),
        ',' => plain("comma"),
        '<' => shift("comma"),
        '.' => plain("dot"),
        '>' => shift("dot"),
        '/' => plain("slash"),
        '?' => shift("slash"),
        '!' => shift("1"),
        '@' => shift("2"),
        '#' => shift("3"),
        '$' => shift("4"),
        '%' => shift("5"),
        '^' => shift("6"),
        '&' => shift("7"),
        '*' => shift("8"),
        '(' => shift("9"),
        ')' => shift("0"),
        // German umlauts on the AltGr layer of us(altgr-intl)
        'ä' => altgr("q"),
        'Ä' => altgr_shift("q"),
        'ö' => altgr("p"),
        'Ö' => altgr_shift("p"),
        'ü' => altgr("y"),
        'Ü' => altgr_shift("y"),
        'ß' => altgr("s"),
        '€' => altgr("5"),
        _ => None,
    }
}

/// Type `text` into the guest key by key (US / US-altgr-intl layout).
pub fn qmp_type_text(socket: &Path, text: &str) -> Result<usize, String> {
    let mut chords = Vec::with_capacity(text.chars().count());
    for c in text.chars() {
        let keys = char_to_qcodes(c)
            .ok_or_else(|| format!("cannot type {c:?}: no key mapping for the US layout"))?;
        chords.push(keys);
    }
    for keys in &chords {
        let keys: Vec<Value> = keys
            .iter()
            .map(|k| json!({ "type": "qcode", "data": k }))
            .collect();
        qmp_execute(
            socket,
            "send-key",
            Some(json!({ "keys": keys, "hold-time": 20 })),
        )?;
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(chords.len())
}

/// `ssh` invocation into the VM whose QMP socket is `socket`, using the key and port the
/// `vm` runner left next to it (`ssh_key`, `ssh-port`). Append the remote command yourself.
pub fn vm_ssh_command(socket: &Path, user: &str) -> Result<std::process::Command, String> {
    let dir = socket
        .parent()
        .ok_or_else(|| "QMP socket has no parent directory".to_string())?;
    let key = dir.join("ssh_key");
    if !key.exists() {
        return Err(format!(
            "no SSH key at {} (start the VM with `nix run .#vm`)",
            key.display()
        ));
    }
    let port = fs::read_to_string(dir.join("ssh-port"))
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or(2222);
    let mut cmd = std::process::Command::new("ssh");
    cmd.arg("-i")
        .arg(&key)
        .args(["-p", &port.to_string()])
        .args(["-o", "IdentitiesOnly=yes"])
        .args(["-o", "StrictHostKeyChecking=no"])
        .args(["-o", "UserKnownHostsFile=/dev/null"])
        .args(["-o", "LogLevel=ERROR"])
        .args(["-o", "ConnectTimeout=5"])
        .arg(format!("{user}@127.0.0.1"));
    Ok(cmd)
}

/// Screenshot through the guest compositor (`vexel-ctl screenshot` over SSH). Needed with
/// virtio-vga-gl, where the scanout is a GL texture and QMP `screendump` has no surface.
pub fn vm_ssh_screenshot_png(socket: &Path) -> Result<Vec<u8>, String> {
    let out = vm_ssh_command(socket, "ml")?
        // The guest login shell may be fish: wrap the script in POSIX sh explicitly
        .arg("sh -c 'f=$(mktemp --suffix=.png) && vexel-ctl screenshot \"$f\" >/dev/null && cat \"$f\"; rc=$?; rm -f \"$f\"; exit $rc'")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed to run ssh: {e}"))?;
    if !out.status.success() || png_dimensions(&out.stdout).is_none() {
        return Err(format!(
            "guest screenshot over SSH failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// Width and height from a PNG's IHDR chunk.
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

fn display_size_file(socket: &Path) -> PathBuf {
    socket.with_file_name("display-size")
}

/// Remember the guest display size next to the QMP socket (written after each screenshot).
pub fn store_display_size(socket: &Path, size: (u32, u32)) {
    let _ = fs::write(
        display_size_file(socket),
        format!("{}x{}\n", size.0, size.1),
    );
}

/// Parse a `WIDTHxHEIGHT` string.
pub fn parse_size(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.trim().split_once(['x', 'X'])?;
    let size = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// Guest display size last seen by a screenshot, else [`DEFAULT_DISPLAY_SIZE`].
pub fn load_display_size(socket: &Path) -> (u32, u32) {
    fs::read_to_string(display_size_file(socket))
        .ok()
        .and_then(|s| parse_size(&s))
        .unwrap_or(DEFAULT_DISPLAY_SIZE)
}

/// Trigger a QEMU `screendump` to `dest` using `format` (`"png"` or `"ppm"`).
pub fn qmp_screendump(socket: &Path, dest: &Path, format: &str) -> Result<Value, String> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("failed creating parent dir: {e}"))?;
    }
    let abs = if dest.is_absolute() {
        dest.to_path_buf()
    } else {
        env::current_dir().map_err(|e| e.to_string())?.join(dest)
    };
    qmp_execute(
        socket,
        "screendump",
        Some(json!({
            "filename": abs.display().to_string(),
            "format": format,
        })),
    )
}

/// Decode a binary `P6` PPM image into `(width, height, rgb_bytes)`.
pub fn decode_ppm_p6_rgb(bytes: &[u8]) -> Result<(u32, u32, &[u8]), String> {
    let mut pos = 0usize;
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'#' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if pos >= bytes.len() {
            return Err("unexpected EOF in PPM header".to_string());
        }
        let start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'#' {
            pos += 1;
        }
        let tok = std::str::from_utf8(&bytes[start..pos])
            .map_err(|_| "non-UTF8 token in PPM header".to_string())?;
        tokens.push(tok);
    }
    if tokens[0] != "P6" {
        return Err(format!("unsupported PPM magic: {}", tokens[0]));
    }
    let width: u32 = tokens[1]
        .parse()
        .map_err(|_| "invalid PPM width".to_string())?;
    let height: u32 = tokens[2]
        .parse()
        .map_err(|_| "invalid PPM height".to_string())?;
    let maxval: u32 = tokens[3]
        .parse()
        .map_err(|_| "invalid PPM maxval".to_string())?;
    if maxval != 255 || width == 0 || height == 0 {
        return Err(format!(
            "unsupported PPM dimensions/maxval: {width}x{height} max={maxval}"
        ));
    }
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return Err("missing single whitespace separator after PPM header".to_string());
    }
    pos += 1;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| "PPM pixel size overflow".to_string())?;
    let end = pos
        .checked_add(expected)
        .ok_or_else(|| "PPM pixel size overflow".to_string())?;
    if bytes.len() < end {
        return Err("truncated PPM pixel data".to_string());
    }
    Ok((width, height, &bytes[pos..end]))
}

/// Resolve and read the trailing `lines` of a VM's `serial.log`.
pub fn read_serial_log_tail(
    explicit_path: Option<&Path>,
    lines: usize,
) -> Result<(PathBuf, String), String> {
    let log_path = if let Some(p) = explicit_path {
        if p.is_dir() {
            p.join("serial.log")
        } else if p.file_name().and_then(|n| n.to_str()) == Some("qmp.sock") {
            p.with_file_name("serial.log")
        } else {
            p.to_path_buf()
        }
    } else if let Some(live) = resolve_qmp_socket(None)
        .ok()
        .map(|sock| sock.with_file_name("serial.log"))
        .filter(|log| log.exists())
    {
        // Prefer the log of the VM that is actually running over stale logs of others
        live
    } else {
        let mut found = None;
        for sock in default_qmp_socket_candidates() {
            let candidate = sock.with_file_name("serial.log");
            if candidate.exists() {
                found = Some(candidate);
                break;
            }
        }
        found.ok_or_else(|| "no VEXEL VM serial.log found".to_string())?
    };

    let content = fs::read_to_string(&log_path)
        .map_err(|e| format!("failed reading {}: {e}", log_path.display()))?;
    let all_lines: Vec<&str> = content.lines().collect();
    let keep = lines.max(1);
    let start = all_lines.len().saturating_sub(keep);
    Ok((log_path, all_lines[start..].join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn parse_key_chord_normalizes_aliases() {
        assert_eq!(parse_key_chord("enter").unwrap(), vec!["ret"]);
        assert_eq!(
            parse_key_chord("ctrl-alt-f2").unwrap(),
            vec!["ctrl", "alt", "f2"]
        );
        assert_eq!(
            parse_key_chord("super-space").unwrap(),
            vec!["meta_l", "spc"]
        );
        assert!(parse_key_chord("   ").is_err());
    }

    #[test]
    fn scale_abs_maps_edges_and_clamps() {
        assert_eq!(scale_abs(0, 2560), 0);
        assert_eq!(scale_abs(2559, 2560), QMP_ABS_MAX);
        assert_eq!(scale_abs(9999, 2560), QMP_ABS_MAX);
        assert_eq!(scale_abs(1280, 2561), QMP_ABS_MAX / 2);
        assert_eq!(scale_abs(5, 1), 0);
    }

    #[test]
    fn char_to_qcodes_covers_shift_and_altgr() {
        assert_eq!(char_to_qcodes('a').unwrap(), vec!["a"]);
        assert_eq!(char_to_qcodes('Z').unwrap(), vec!["shift", "z"]);
        assert_eq!(char_to_qcodes('?').unwrap(), vec!["shift", "slash"]);
        assert_eq!(char_to_qcodes('ü').unwrap(), vec!["alt_r", "y"]);
        assert_eq!(char_to_qcodes('Ö').unwrap(), vec!["alt_r", "shift", "p"]);
        assert!(char_to_qcodes('😀').is_none());
    }

    #[test]
    fn size_and_png_header_parsing() {
        assert_eq!(parse_size("2560x1440\n"), Some((2560, 1440)));
        assert_eq!(parse_size("0x10"), None);
        assert_eq!(parse_size("junk"), None);
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        assert_eq!(png_dimensions(&png), Some((1920, 1080)));
        assert_eq!(png_dimensions(b"nope"), None);
        assert!(normalize_button("Right").is_ok());
        assert!(normalize_button("wheel").is_err());
    }

    #[test]
    fn decode_ppm_p6_parses_with_comment() {
        let mut data = b"P6\n# QEMU screendump\n2 1\n255\n".to_vec();
        data.extend_from_slice(&[255, 0, 0, 0, 255, 0]);
        let (w, h, rgb) = decode_ppm_p6_rgb(&data).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgb, &[255, 0, 0, 0, 255, 0]);
    }

    #[test]
    fn qmp_execute_handles_greeting_events_and_return() {
        let sock_path = env::temp_dir().join(format!(
            "vexel-qmp-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            writeln!(
                writer,
                r#"{{"QMP":{{"version":{{"qemu":{{"major":9}}}}}}}}"#
            )
            .unwrap();
            writer.flush().unwrap();

            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("qmp_capabilities"));
            writeln!(writer, r#"{{"return":{{}}}}"#).unwrap();
            writer.flush().unwrap();

            line.clear();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains("query-status"));
            writeln!(
                writer,
                r#"{{"event":"RESUME","timestamp":{{"seconds":1}}}}"#
            )
            .unwrap();
            writeln!(
                writer,
                r#"{{"return":{{"running":true,"status":"running"}}}}"#
            )
            .unwrap();
            writer.flush().unwrap();
        });

        let res = qmp_status(&sock_path).unwrap();
        assert_eq!(res["running"], true);
        assert_eq!(res["status"], "running");

        handle.join().unwrap();
        let _ = fs::remove_file(&sock_path);
    }
}
