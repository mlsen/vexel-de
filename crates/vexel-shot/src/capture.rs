use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, OutputInfo, Theme, WindowInfo};
use vexel_ui::{Canvas, Color};

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// The monitor shown.
    pub output: Option<OutputInfo>,
    /// The window in use on that monitor when the picture was taken.
    pub window: Option<WindowInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Select,
    Rect,
    Arrow,
    Highlight,
    Freehand,
    Blur,
}

#[derive(Debug, Clone)]
pub enum Annotation {
    Rect {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        color: Color,
    },
    Arrow {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        color: Color,
    },
    Highlight {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        color: Color,
    },
    Freehand {
        points: Vec<(f32, f32)>,
        color: Color,
    },
    Blur {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        block_size: u32,
    },
}

fn decode_vxsh(mut bytes: Vec<u8>) -> Result<CapturedFrame, String> {
    let (width, height, rgba) = vexel_protocol::decode_vxsh_rgba(&bytes).map_err(|_| {
        vexel_i18n::t(if bytes.len() < 12 || !bytes.starts_with(b"VXSH") {
            "shot.err_invalid_format"
        } else {
            "shot.err_incomplete_buffer"
        })
    })?;
    // Reuse the read buffer instead of allocating a second full screen of pixels.
    bytes.truncate(12 + rgba.len());
    bytes.drain(..12);
    Ok(CapturedFrame {
        width,
        height,
        rgba: bytes,
        output: None,
        window: None,
    })
}

/// Older compositors can deliver the dump without providing the monitor and window names.
/// A definite rejection, on the other hand, must not be reported as a timeout.
fn parse_capture_reply(line: &str) -> Result<(Option<String>, Option<WindowInfo>), String> {
    let Ok(reply) = serde_json::from_str::<IpcResponse>(line) else {
        return Ok((None, None));
    };
    if let Some(error) = reply.error {
        return Err(error.message);
    }
    let Some(mut result) = reply.result else {
        return Ok((None, None));
    };
    let output = result["output"].as_str().map(str::to_string);
    let window = serde_json::from_value(result["window"].take()).ok();
    Ok((output, window))
}

/// The monitor a `frame_w` x `frame_h` picture was taken from. `name` is what the compositor
/// said; without it only the size is left to go by (primary first on ties).
fn find_frame_output(
    outputs: &[OutputInfo],
    name: Option<&str>,
    frame_w: u32,
    frame_h: u32,
) -> Option<OutputInfo> {
    if let Some(name) = name {
        // The named output may have disappeared while its pixels were in flight.
        return outputs.iter().find(|o| o.name == name).cloned();
    }
    let matches = |o: &&OutputInfo| {
        let (pw, ph) = (o.width.max(0) as u32, o.height.max(0) as u32);
        (pw == frame_w && ph == frame_h) || (pw == frame_h && ph == frame_w)
    };
    outputs
        .iter()
        .filter(matches)
        .find(|o| o.primary)
        .or_else(|| outputs.iter().find(matches))
        .or_else(|| outputs.iter().find(|o| o.primary))
        .or_else(|| outputs.first())
        .cloned()
}

pub fn staging_dir() -> io::Result<tempfile::TempDir> {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .filter(|s| !s.is_empty())
        .map_or_else(env::temp_dir, PathBuf::from);
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(runtime)
}

pub fn request_wm_capture(resolve_output: bool) -> Result<CapturedFrame, String> {
    let dir = staging_dir().map_err(|e| e.to_string())?;
    let dump_path = dir.path().join("frame.vxsh");

    let sock = default_socket_path();
    let mut stream = UnixStream::connect(&sock)
        .map_err(|e| vexel_i18n::tf("shot.err_ipc", &[("error", &e.to_string())]))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));

    let req = IpcRequest::new(
        1,
        IpcMethod::CaptureScreen {
            path: dump_path.display().to_string(),
            output: None,
        },
    );
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{line}").map_err(|e| e.to_string())?;
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let _ = reader.read_line(&mut resp_line);
    let (output_name, window) = parse_capture_reply(&resp_line)?;

    // Wait up to 800ms for vexel-wm's next rendered frame to atomically land the dump
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline {
        if dump_path.exists() {
            let data = fs::read(&dump_path).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&dump_path);
            let mut frame = decode_vxsh(data)?;
            // --full only needs the pixels, even if the display was disconnected.
            if !resolve_output {
                return Ok(frame);
            }
            frame.output = find_frame_output(
                &query_wm_outputs(),
                output_name.as_deref(),
                frame.width,
                frame.height,
            );
            if output_name.is_some() && frame.output.is_none() {
                return Err(vexel_i18n::t("shot.err_output_changed"));
            }
            frame.window = window;
            return Ok(frame);
        }
        thread::sleep(Duration::from_millis(8));
    }
    Err(vexel_i18n::t("shot.err_capture_timeout"))
}

/// Asks vexel-wm for a picture written to `path` and waits for it at most `timeout`.
pub fn capture_to_file(
    path: &Path,
    request: impl FnOnce(String) -> IpcMethod,
    timeout: Duration,
) -> Option<CapturedFrame> {
    let _ = fs::remove_file(path);
    call_wm::<serde_json::Value>(request(path.display().to_string()))?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        // Renamed into place, so it is complete once it is there.
        if let Ok(data) = fs::read(path) {
            let _ = fs::remove_file(path);
            return decode_vxsh(data).ok();
        }
        thread::sleep(Duration::from_millis(4));
    }
    None
}

/// One request to vexel-wm and the result of its reply.
pub fn call_wm<T: serde::de::DeserializeOwned>(method: IpcMethod) -> Option<T> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    let line = serde_json::to_string(&IpcRequest::new(1, method)).ok()?;
    writeln!(stream, "{line}").ok()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).ok()?;
    let reply: IpcResponse = serde_json::from_str(&reply).ok()?;
    serde_json::from_value(reply.result?).ok()
}

pub fn query_wm_theme() -> Option<Theme> {
    call_wm(IpcMethod::GetTheme)
}

pub fn query_wm_outputs() -> Vec<OutputInfo> {
    call_wm(IpcMethod::ListOutputs).unwrap_or_default()
}

impl CapturedFrame {
    /// The recorder takes global coordinates. Check that the selected pixels
    /// still describe the same region before handing it those coordinates.
    pub fn recording_layout_unchanged(&self, outputs: &[OutputInfo]) -> bool {
        let Some(old) = &self.output else {
            return false;
        };
        outputs.iter().any(|o| {
            old.name == o.name
                && (old.x, old.y) == (o.x, o.y)
                && (old.width, old.height) == (o.width, o.height)
                && (old.logical_width, old.logical_height) == (o.logical_width, o.logical_height)
                && old.transform == o.transform
        })
    }

    /// Frame pixels per logical pixel of the monitor shown.
    fn pixels_per_logical(&self) -> Option<(f64, f64)> {
        let o = self.output.as_ref()?;
        let ratio = |pixels: u32, logical: i32| {
            if logical > 0 {
                f64::from(pixels) / f64::from(logical)
            } else {
                f64::from(o.scale.max(0.5))
            }
        };
        Some((
            ratio(self.width, o.logical_width),
            ratio(self.height, o.logical_height),
        ))
    }

    /// Where the window in use lies in the picture, in frame pixels `(x0, y0, x1, y1)`.
    /// `None` when the monitor shown has no window.
    pub fn window_selection(&self) -> Option<(f32, f32, f32, f32)> {
        let win = self.window.as_ref()?;
        let out = self.output.as_ref().filter(|o| o.name == win.output)?;
        let (sx, sy) = self.pixels_per_logical()?;
        let edge = |pos: i32, origin: i32, scale: f64, max: u32| {
            (f64::from(pos - origin) * scale).clamp(0.0, f64::from(max)) as f32
        };
        let x0 = edge(win.x, out.x, sx, self.width);
        let y0 = edge(win.y, out.y, sy, self.height);
        let x1 = edge(win.x + win.width, out.x, sx, self.width);
        let y1 = edge(win.y + win.height, out.y, sy, self.height);
        (x1 - x0 >= 16.0 && y1 - y0 >= 16.0).then_some((x0, y0, x1, y1))
    }

    /// Converts a selection in frame pixels into global logical compositor coordinates, which
    /// is what `wf-recorder -g` expects.
    pub fn selection_to_global_logical(
        &self,
        (x, y, w, h): (u32, u32, u32, u32),
    ) -> (i32, i32, u32, u32) {
        let (Some(o), Some((sx, sy))) = (self.output.as_ref(), self.pixels_per_logical()) else {
            return (x as i32, y as i32, w, h);
        };
        // Round both edges. Rounding offset and width independently can push
        // the far edge one logical pixel onto the next monitor at 2x.
        let axis = |pos: u32, length: u32, pixels: u32, scale: f64| {
            let edge = |p: u32| (f64::from(p) / scale).round() as i32;
            let limit = edge(pixels).max(2);
            let start = edge(pos).min(limit - 2);
            let end = edge(pos.saturating_add(length)).clamp(start + 2, limit);
            (start, (end - start) as u32)
        };
        let (x, w) = axis(x, w, self.width, sx);
        let (y, h) = axis(y, h, self.height, sy);
        (o.x + x, o.y + y, w, h)
    }
}

pub fn spawn_via_wm(cmd: &str) {
    let sock = default_socket_path();
    if let Ok(mut stream) = UnixStream::connect(sock) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        let req = IpcRequest::new(
            2,
            IpcMethod::Spawn {
                command: cmd.to_string(),
            },
        );
        if let Ok(line) = serde_json::to_string(&req) {
            let _ = writeln!(stream, "{line}");
        }
    }
}

pub fn open_in_viewer(path: &Path) {
    let view_bin = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-view")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("vexel-view"));
    let _ = Command::new(view_bin)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn home_dir() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_else(|| "/tmp".into()))
}

/// The folder set in `shot.kdl`; `~` stands for the home folder.
fn custom_save_dir(raw: Option<&str>, home: &Path) -> Option<PathBuf> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    Some(match raw.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => home.join(raw),
    })
}

/// Looks up a folder such as `XDG_PICTURES_DIR` in the contents of `user-dirs.dirs`, where
/// the system keeps the translated names (`~/Bilder`). An entry that is the home folder
/// itself means the folder is switched off.
fn parse_user_dir(contents: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let value = contents.lines().rev().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_matches('"').replace('\\', ""))
    })?;
    let dir = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(value),
    };
    (dir.is_absolute() && dir != home).then_some(dir)
}

fn user_dir(key: &str, home: &Path) -> Option<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let contents = fs::read_to_string(config.join("user-dirs.dirs")).ok()?;
    parse_user_dir(&contents, key, home)
}

pub fn default_screenshot_path_in(custom_dir: Option<&str>) -> PathBuf {
    let home = home_dir();
    let dir = custom_save_dir(custom_dir, &home).unwrap_or_else(|| {
        user_dir("XDG_PICTURES_DIR", &home)
            .unwrap_or_else(|| home.join("Pictures"))
            .join("Screenshots")
    });
    let mut now: libc::time_t = 0;
    unsafe { libc::time(&mut now) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };

    let stem = format!(
        "vexel-{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    dir.join(format!("{stem}.png"))
}

/// Draws all annotations onto `canvas`, translating from source coordinates by `(ox, oy)` and scaling by `scale`.
/// Screen area `(x, y, w, h)` in canvas pixels that `ann` paints when rendered with
/// [`render_annotations`] at offset `(ox, oy)` and scale `(sx, sy)`, padded for strokes and
/// arrowheads. Lets the overlay repaint only this area while an annotation is being drawn.
pub fn annotation_bounds(
    ann: &Annotation,
    ox: f32,
    oy: f32,
    sx: f32,
    sy: f32,
) -> Option<(i32, i32, i32, i32)> {
    let stroke = (3.0 * sx.min(sy)).max(2.0);
    let (min_x, min_y, max_x, max_y, pad) = match ann {
        Annotation::Rect { x0, y0, x1, y1, .. } | Annotation::Highlight { x0, y0, x1, y1, .. } => (
            x0.min(*x1),
            y0.min(*y1),
            x0.max(*x1),
            y0.max(*y1),
            stroke + 2.0,
        ),
        Annotation::Blur { x0, y0, x1, y1, .. } => {
            (x0.min(*x1), y0.min(*y1), x0.max(*x1), y0.max(*y1), 2.0)
        }
        Annotation::Arrow { x0, y0, x1, y1, .. } => {
            let head = (14.0 * sx.min(sy)).clamp(10.0, 26.0);
            (
                x0.min(*x1),
                y0.min(*y1),
                x0.max(*x1),
                y0.max(*y1),
                head + stroke + 2.0,
            )
        }
        Annotation::Freehand { points, .. } => {
            let first = points.first()?;
            let (mut a, mut b, mut c, mut d) = (first.0, first.1, first.0, first.1);
            for &(px, py) in points {
                a = a.min(px);
                b = b.min(py);
                c = c.max(px);
                d = d.max(py);
            }
            (a, b, c, d, stroke + 2.0)
        }
    };
    let x0 = ((min_x - ox) * sx - pad).floor() as i32;
    let y0 = ((min_y - oy) * sy - pad).floor() as i32;
    let x1 = ((max_x - ox) * sx + pad).ceil() as i32;
    let y1 = ((max_y - oy) * sy + pad).ceil() as i32;
    Some((x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
}

pub fn render_annotations(
    canvas: &mut Canvas,
    annotations: &[Annotation],
    ox: f32,
    oy: f32,
    sx: f32,
    sy: f32,
) {
    let stroke = (3.0 * sx.min(sy)).max(2.0);
    for ann in annotations {
        match ann {
            Annotation::Rect {
                x0,
                y0,
                x1,
                y1,
                color,
            } => {
                let rx = (x0.min(*x1) - ox) * sx;
                let ry = (y0.min(*y1) - oy) * sy;
                let rw = ((x1 - x0).abs() * sx).max(2.0);
                let rh = ((y1 - y0).abs() * sy).max(2.0);
                canvas.stroke_rounded_rect(rx, ry, rw, rh, 2.0, stroke, *color);
            }
            Annotation::Highlight {
                x0,
                y0,
                x1,
                y1,
                color,
            } => {
                let rx = (x0.min(*x1) - ox) * sx;
                let ry = (y0.min(*y1) - oy) * sy;
                let rw = ((x1 - x0).abs() * sx).max(2.0);
                let rh = ((y1 - y0).abs() * sy).max(2.0);
                canvas.fill_rect_fast(
                    rx as i32,
                    ry as i32,
                    rw as i32,
                    rh as i32,
                    color.with_alpha(95),
                );
            }
            Annotation::Arrow {
                x0,
                y0,
                x1,
                y1,
                color,
            } => {
                let ax0 = (*x0 - ox) * sx;
                let ay0 = (*y0 - oy) * sy;
                let ax1 = (*x1 - ox) * sx;
                let ay1 = (*y1 - oy) * sy;
                canvas.draw_line_aa(ax0, ay0, ax1, ay1, stroke, *color);

                // Arrowhead wings
                let dx = ax1 - ax0;
                let dy = ay1 - ay0;
                let len = (dx * dx + dy * dy).sqrt();
                if len > 6.0 {
                    let ux = dx / len;
                    let uy = dy / len;
                    let head = (14.0 * sx.min(sy)).clamp(10.0, 26.0);
                    let angle = 0.48_f32;
                    let (sin_a, cos_a) = angle.sin_cos();
                    let lx = ax1 - head * (ux * cos_a - uy * sin_a);
                    let ly = ay1 - head * (ux * sin_a + uy * cos_a);
                    let rx = ax1 - head * (ux * cos_a + uy * sin_a);
                    let ry = ay1 - head * (-ux * sin_a + uy * cos_a);
                    canvas.draw_polyline_aa(&[(lx, ly), (ax1, ay1), (rx, ry)], stroke, *color);
                }
            }
            Annotation::Freehand { points, color } => {
                let pts: Vec<(f32, f32)> = points
                    .iter()
                    .map(|&(px, py)| ((px - ox) * sx, (py - oy) * sy))
                    .collect();
                canvas.draw_polyline_aa(&pts, stroke, *color);
            }
            Annotation::Blur {
                x0,
                y0,
                x1,
                y1,
                block_size,
            } => {
                let rx = ((x0.min(*x1) - ox) * sx).round() as i32;
                let ry = ((y0.min(*y1) - oy) * sy).round() as i32;
                let rw = ((x1 - x0).abs() * sx).round() as i32;
                let rh = ((y1 - y0).abs() * sy).round() as i32;
                let blk = ((*block_size as f32) * sx.min(sy)).round().max(4.0) as usize;
                apply_pixelate_rect(canvas, rx, ry, rw, rh, blk);
            }
        }
    }
}

/// Applies true block-mosaic pixelation directly to `canvas` inside `(rx, ry, rw, rh)`.
pub fn apply_pixelate_rect(
    canvas: &mut Canvas,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    block_size: usize,
) {
    if rw <= 0 || rh <= 0 {
        return;
    }
    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    let x0 = rx.clamp(0, cw) as usize;
    let y0 = ry.clamp(0, ch) as usize;
    let x1 = (rx + rw).clamp(0, cw) as usize;
    let y1 = (ry + rh).clamp(0, ch) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let step = block_size.max(2);
    let stride = cw as usize;
    let data = canvas.as_rgba_bytes_mut();

    let mut by = y0;
    while by < y1 {
        let by_end = (by + step).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let bx_end = (bx + step).min(x1);
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;
            let mut sa = 0u64;
            let mut cnt = 0u64;
            for py in by..by_end {
                let row = py * stride;
                for px in bx..bx_end {
                    let off = (row + px) * 4;
                    sr += data[off] as u64;
                    sg += data[off + 1] as u64;
                    sb += data[off + 2] as u64;
                    sa += data[off + 3] as u64;
                    cnt += 1;
                }
            }
            if let Some(r) = sr.checked_div(cnt) {
                let r = r as u8;
                let g = (sg / cnt) as u8;
                let b = (sb / cnt) as u8;
                let a = (sa / cnt) as u8;
                for py in by..by_end {
                    let row = py * stride;
                    for px in bx..bx_end {
                        let off = (row + px) * 4;
                        data[off] = r;
                        data[off + 1] = g;
                        data[off + 2] = b;
                        data[off + 3] = a;
                    }
                }
            }
            bx = bx_end;
        }
        by = by_end;
    }
}

/// Crops `frame` to `(x, y, w, h)` in frame pixels, burns in annotations, and encodes PNG bytes.
pub fn encode_cropped_png(
    frame: &CapturedFrame,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    annotations: &[Annotation],
) -> Result<Vec<u8>, String> {
    if frame.width == 0
        || frame.height == 0
        || (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|n| n.checked_mul(4))
            .is_none_or(|n| n > frame.rgba.len())
    {
        return Err(vexel_i18n::t("shot.err_incomplete_buffer"));
    }
    let x = crop_x.min(frame.width - 1);
    let y = crop_y.min(frame.height - 1);
    let w = crop_w.clamp(1, frame.width - x);
    let h = crop_h.clamp(1, frame.height - y);
    let encode = |pixels: &[u8]| {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(pixels, w, h, ExtendedColorType::Rgba8)
            .map_err(|e| e.to_string())?;
        Ok(png)
    };

    if annotations.is_empty() {
        // A full-width crop is already contiguous straight-alpha RGBA.
        let stride = frame.width as usize * 4;
        let rows = &frame.rgba[y as usize * stride..(y + h) as usize * stride];
        if w == frame.width {
            return encode(rows);
        }
        let start = x as usize * 4;
        let len = w as usize * 4;
        let mut cropped = Vec::with_capacity(len * h as usize);
        for row in rows.chunks_exact(stride) {
            cropped.extend_from_slice(&row[start..start + len]);
        }
        return encode(&cropped);
    }

    // Clip directly into the annotation canvas, then turn its premultiplied pixels back
    // into straight-alpha RGBA in place as the last operation before encoding.
    let mut canvas =
        Canvas::new(w, h).ok_or_else(|| vexel_i18n::t("shot.err_incomplete_buffer"))?;
    canvas.draw_rgba_scaled(
        &frame.rgba,
        frame.width,
        frame.height,
        -(x as i32),
        -(y as i32),
        frame.width as i32,
        frame.height as i32,
    );
    render_annotations(&mut canvas, annotations, x as f32, y as f32, 1.0, 1.0);
    let pixels = canvas.as_rgba_bytes_mut();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a != 255 && a != 0 {
            let af = a as f32 / 255.0;
            for channel in &mut pixel[..3] {
                *channel = ((*channel as f32 / af).round()).min(255.0) as u8;
            }
        }
    }
    encode(pixels)
}

/// Publish a complete screenshot without replacing another shot taken during
/// the same second. The returned path includes the suffix we actually won.
pub fn save_png_file(path: &Path, png_bytes: &[u8]) -> std::io::Result<PathBuf> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(png_bytes)?;
    tmp.as_file().sync_data()?;
    let mut candidate = path.to_path_buf();
    let mut n = 0u32;
    loop {
        match tmp.persist_noclobber(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
                tmp = err.file;
                n += 1;
                let mut name = path.file_stem().unwrap_or_default().to_owned();
                name.push(format!("-{n}.png"));
                candidate.set_file_name(name);
            }
            Err(err) => return Err(err.error),
        }
    }
}

// A server-owned selection does not trigger the usual client selection hook.
fn add_to_history(flag: &str, data: &[u8]) {
    let clip_bin = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-clip")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("vexel-clip"));
    // The clipboard already owns the data. A busy history lock or a helper
    // that stops reading must not keep the exporter alive indefinitely.
    let _ = vexel_protocol::sys::run_cmd_with_bytes_timeout(
        clip_bin,
        &[flag],
        data,
        Duration::from_secs(2),
    );
}

pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> bool {
    let runtime = env::var_os("XDG_RUNTIME_DIR").map_or_else(env::temp_dir, PathBuf::from);
    if offer_png(&runtime, png_bytes, |path| {
        vexel_ui::widgets::set_wm_clipboard(None, Some(path))
    }) {
        add_to_history("--ingest-png", png_bytes);
        true
    } else {
        vexel_protocol::sys::wl_copy(png_bytes, Some("image/png"))
    }
}

/// Keep the private file alive until the WM has read it, then unlink it even
/// if the request was refused. Two callers must not share a staging file.
fn offer_png(dir: &Path, png: &[u8], offer: impl FnOnce(&Path) -> bool) -> bool {
    let Ok(mut file) = tempfile::NamedTempFile::new_in(dir) else {
        return false;
    };
    file.write_all(png).is_ok() && offer(file.path())
}

pub fn copy_text_to_clipboard(text: &str) -> bool {
    if vexel_ui::widgets::set_wm_clipboard(Some(text), None) {
        add_to_history("--ingest-text", text.as_bytes());
        true
    } else {
        vexel_protocol::sys::wl_copy(text.as_bytes(), None)
    }
}

/// Run local OCR via `tesseract` on cropped PNG bytes.
pub fn run_ocr_on_png(png_bytes: &[u8]) -> Result<String, String> {
    let try_lang = |lang: &str| -> Result<std::process::Output, std::io::Error> {
        let mut child = Command::new("tesseract")
            .args(["stdin", "stdout", "-l", lang, "--psm", "6"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(png_bytes);
        }
        child.wait_with_output()
    };

    let output = match try_lang("deu+eng") {
        Ok(out) if out.status.success() => out,
        Ok(_) => match try_lang("eng") {
            Ok(out) if out.status.success() => out,
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(if stderr.is_empty() {
                    vexel_i18n::t("shot.ocr_failed")
                } else {
                    stderr
                });
            }
            Err(_) => return Err(vexel_i18n::t("shot.ocr_missing")),
        },
        Err(_) => return Err(vexel_i18n::t("shot.ocr_missing")),
    };

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Pidfile of a running region recording. Only under `$XDG_RUNTIME_DIR` (private to the
/// user); without it recording is unavailable rather than falling back to `/tmp`.
pub fn recording_pid_path() -> Option<PathBuf> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(runtime).join("vexel-shot-recording.pid"))
}

/// Recorder binaries we start and are therefore allowed to signal.
const RECORDERS: [&str; 2] = ["wf-recorder", "wl-screenrec"];

/// Format an even-dimension region geometry string `"X,Y WxH"` for `wf-recorder` / `wl-screenrec`.
pub fn format_even_region_geometry(x: i32, y: i32, w: u32, h: u32) -> (i32, i32, u32, u32, String) {
    let ew = (w.max(2) / 2) * 2;
    let eh = (h.max(2) / 2) * 2;
    (x, y, ew, eh, format!("{x},{y} {ew}x{eh}"))
}

fn default_recording_path(save_dir: Option<&str>) -> std::io::Result<PathBuf> {
    let home = home_dir();
    let base = custom_save_dir(save_dir, &home)
        .or_else(|| user_dir("XDG_VIDEOS_DIR", &home))
        .or_else(|| Some(home.join("Videos")).filter(|dir| dir.is_dir()))
        .or_else(|| user_dir("XDG_PICTURES_DIR", &home))
        .unwrap_or_else(|| home.join("Pictures"));
    fs::create_dir_all(&base)?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    recording_path(&base, ts)
}

fn recording_path(base: &Path, ts: u64) -> std::io::Result<PathBuf> {
    let mut path = base.join(format!("vexel-rec-{ts}.mp4"));
    for n in 1.. {
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(e),
            Ok(_) => path = base.join(format!("vexel-rec-{ts}-{n}.mp4")),
        }
    }
    unreachable!()
}

/// Parses `"<pid>\n<output path>\n"`.
pub fn parse_recording_pidfile(raw: &str) -> Option<(u32, String)> {
    let (pid, path) = raw.split_once('\n')?;
    let pid: u32 = pid.trim().parse().ok()?;
    let path = path.strip_suffix('\n').unwrap_or(path);
    if !(2..=i32::MAX as u32).contains(&pid) || path.is_empty() {
        return None;
    }
    Some((pid, path.to_owned()))
}

/// True if the kernel task name `comm` belongs to one of our recorders. A Nix
/// `makeWrapper` binary runs as `.<name>-wrapped`, cut to the 15 bytes a comm holds.
fn comm_is_recorder(comm: &str) -> bool {
    let comm = comm.trim();
    RECORDERS.iter().any(|bin| {
        let wrapped = format!(".{bin}-wrapped");
        comm == *bin || comm == &wrapped[..wrapped.len().min(15)]
    })
}

/// Serialize starts and stops across shortcut invocations. The lock file stays in
/// the private runtime directory so that all contenders lock the same inode.
fn lock_recording(pid_path: &Path) -> Result<fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(pid_path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(vexel_i18n::t("shot.rec_busy")),
        Err(std::fs::TryLockError::Error(e)) => Err(e.to_string()),
    }
}

/// Check the output path as well as the process name. A reused PID could refer
/// to an independently started recording with the same executable.
fn pid_is_recorder(pid: u32, path: &str) -> std::io::Result<bool> {
    let check = || -> std::io::Result<bool> {
        let comm = fs::read_to_string(format!("/proc/{pid}/comm"))?;
        if !comm_is_recorder(&comm) {
            return Ok(false);
        }
        let cmd = fs::read(format!("/proc/{pid}/cmdline"))?;
        let mut args = cmd.split(|&byte| byte == 0);
        Ok(args.any(|arg| arg == b"-f") && args.next() == Some(path.as_bytes()))
    };
    match check() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

/// Read and retire stale markers only while holding the recording lock.
fn active_recording(pid_path: &Path) -> std::io::Result<Option<(u32, String)>> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(pid_path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut raw = String::new();
    file.take(8192).read_to_string(&mut raw)?;
    if let Some((pid, path)) = parse_recording_pidfile(&raw) {
        if pid_is_recorder(pid, &path)? {
            return Ok(Some((pid, path)));
        }
    }
    fs::remove_file(pid_path)?;
    Ok(None)
}

fn signal_and_clear(
    pid_path: &Path,
    signal: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    // A failed signal must leave the marker available for another attempt.
    signal()?;
    fs::remove_file(pid_path)
}

/// SIGINT requests finalization. Delivery alone does not mean the recorder
/// stopped capturing. Pin its identity before checking the command line again.
fn finish_recorder(pid: u32, path: &str, timeout: Duration) -> io::Result<()> {
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if raw < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOSYS) {
            return Err(err);
        }
        // On kernels before Linux 5.3, check immediately before signaling.
        if !pid_is_recorder(pid, path)? {
            return Err(io::Error::from_raw_os_error(libc::ESRCH));
        }
        if unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + timeout;
        while pid_is_recorder(pid, path)? {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        return Ok(());
    }

    // SAFETY: pidfd_open returned a new descriptor owned by this invocation.
    let pidfd = unsafe { OwnedFd::from_raw_fd(raw as _) };
    if !pid_is_recorder(pid, path)? {
        return Err(io::Error::from_raw_os_error(libc::ESRCH));
    }
    let sent = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGINT,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if sent != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut poll = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().min(i32::MAX as _) as i32;
    match unsafe { libc::poll(&mut poll, 1, ms) } {
        -1 => Err(io::Error::last_os_error()),
        0 => Err(io::ErrorKind::TimedOut.into()),
        _ if poll.revents & (libc::POLLIN | libc::POLLHUP) != 0 => Ok(()),
        _ => Err(io::ErrorKind::Other.into()),
    }
}

pub fn stop_active_recording() -> Result<Option<String>, String> {
    let Some(pid_path) = recording_pid_path() else {
        return Ok(None);
    };
    if !pid_path.try_exists().map_err(|e| e.to_string())?
        && !pid_path
            .with_extension("lock")
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Ok(None);
    }
    let _lock = lock_recording(&pid_path)?;
    let Some((pid, path)) = active_recording(&pid_path).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    signal_and_clear(&pid_path, || {
        finish_recorder(pid, &path, Duration::from_secs(2))
    })
    .map_err(|e| match e.kind() {
        io::ErrorKind::TimedOut => vexel_i18n::t("shot.rec_stop_timeout"),
        _ => e.to_string(),
    })?;
    Ok(Some(path))
}

fn command_in_path(bin: &str) -> bool {
    env::var_os("PATH").is_some_and(|paths| {
        env::split_paths(&paths).any(|dir| {
            fs::metadata(dir.join(bin))
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        })
    })
}

fn write_pidfile(pid_path: &Path, contents: &str) -> std::io::Result<()> {
    let dir = pid_path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(contents.as_bytes())?;
    file.persist_noclobber(pid_path)?;
    Ok(())
}

/// How long a recorder has to survive to count as running. It opens the output, the encoder
/// and the file first, and gives up right there when one of them does not work.
const RECORDER_START: Duration = Duration::from_millis(500);

/// Starts `cmd` and returns it once it has kept running for [`RECORDER_START`], or what it
/// said when it ended before.
fn spawn_recorder(cmd: &mut Command, runtime: &Path) -> Result<Child, String> {
    // An anonymous file instead of a pipe: the recorder outlives us and keeps logging.
    let mut log = tempfile::tempfile_in(runtime).map_err(|e| e.to_string())?;
    let stderr = log.try_clone().map_err(|e| e.to_string())?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .map_err(|e| e.to_string())?;

    let deadline = Instant::now() + RECORDER_START;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let mut said = Vec::new();
            let _ = log.rewind();
            let _ = log.take(64 * 1024).read_to_end(&mut said);
            let said = String::from_utf8_lossy(&said);
            let last = said.lines().map(str::trim).rfind(|l| !l.is_empty());
            return Err(last.map_or_else(|| status.to_string(), str::to_string));
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(child)
}

/// Start recording the given region (global logical coordinates) in a detached recorder.
pub fn start_region_recording(
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    save_dir: Option<&str>,
) -> Result<PathBuf, String> {
    let pid_path = recording_pid_path().ok_or_else(|| vexel_i18n::t("shot.rec_no_runtime_dir"))?;
    let _lock = lock_recording(&pid_path)?;
    if active_recording(&pid_path)
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Err(vexel_i18n::t("shot.rec_busy"));
    }
    let (_, _, _, _, geom) = format_even_region_geometry(x, y, w, h);
    let out_path = default_recording_path(save_dir)
        .map_err(|e| vexel_i18n::tf("shot.rec_launch_failed", &[("error", &e.to_string())]))?;
    let out_str = out_path.display().to_string();

    let recorder = RECORDERS
        .into_iter()
        .find(|bin| command_in_path(bin))
        .ok_or_else(|| vexel_i18n::t("shot.rec_missing"))?;
    let child = spawn_recorder(
        Command::new(recorder).args(["-g", &geom, "-f", &out_str]),
        pid_path.parent().unwrap_or(Path::new(".")),
    )
    .map_err(|e| vexel_i18n::tf("shot.rec_launch_failed", &[("error", &e)]))?;

    let pid = child.id();
    if let Err(e) = write_pidfile(&pid_path, &format!("{pid}\n{out_str}\n")) {
        // Without a pidfile the recording could never be stopped from the shortcut.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGINT);
        }
        return Err(vexel_i18n::tf(
            "shot.rec_launch_failed",
            &[("error", &e.to_string())],
        ));
    }
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_and_picker_previews_have_private_directories() {
        let dir = staging_dir().unwrap();
        assert_eq!(
            dir.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn clipboard_images_are_distinct_and_removed_after_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!offer_png(dir.path(), b"first", |one| {
            assert!(offer_png(dir.path(), b"second", |two| {
                assert_ne!(one, two);
                assert_eq!(fs::read(two).unwrap(), b"second");
                true
            }));
            assert_eq!(fs::read(one).unwrap(), b"first");
            false
        }));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn simultaneous_screenshots_never_replace_each_other_or_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vexel.png");
        let other = path.with_extension("png.tmp");
        fs::write(&path, "original").unwrap();
        fs::write(&other, "unrelated").unwrap();
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0u8..8)
                .map(|n| {
                    let path = &path;
                    scope.spawn(move || (n, save_png_file(path, &[n]).unwrap()))
                })
                .collect();
            for job in jobs {
                let (n, saved) = job.join().unwrap();
                assert_eq!(fs::read(saved).unwrap(), [n]);
            }
        });
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read(&other).unwrap(), b"unrelated");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 10);
    }

    #[test]
    fn recording_names_skip_existing_files_and_dangling_links() {
        let dir = tempfile::tempdir().unwrap();
        let first = recording_path(dir.path(), 42).unwrap();
        fs::write(&first, "recording").unwrap();
        let second = recording_path(dir.path(), 42).unwrap();
        std::os::unix::fs::symlink("missing", &second).unwrap();
        let third = recording_path(dir.path(), 42).unwrap();
        assert_eq!(third, dir.path().join("vexel-rec-42-2.mp4"));
        assert_eq!(fs::read(first).unwrap(), b"recording");
        assert!(second.is_symlink());
    }

    #[test]
    fn a_recorder_that_gives_up_at_once_is_reported_with_its_reason() {
        let runtime = tempfile::tempdir().unwrap();
        let run =
            |script: &str| spawn_recorder(Command::new("sh").args(["-c", script]), runtime.path());

        assert_eq!(
            run("echo starting >&2; echo 'no such encoder' >&2; echo >&2; exit 1").unwrap_err(),
            "no such encoder"
        );
        assert!(run("exit 3").unwrap_err().contains('3'));
        assert!(
            spawn_recorder(&mut Command::new("/nonexistent/recorder"), runtime.path()).is_err()
        );

        let mut child = run("echo recording >&2; exec sleep 30").unwrap();
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(fs::read_dir(runtime.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_tilde_in_the_save_folder_is_the_home_folder() {
        let home = Path::new("/home/u");
        let dir = |raw| custom_save_dir(Some(raw), home);
        assert_eq!(dir("~/Bilder"), Some("/home/u/Bilder".into()));
        assert_eq!(dir(" ~ "), Some("/home/u".into()));
        assert_eq!(dir("/mnt/shots"), Some("/mnt/shots".into()));
        assert_eq!(dir("Bilder"), Some("/home/u/Bilder".into()));
        assert_eq!(dir("  "), None);
        assert_eq!(custom_save_dir(None, home), None);
    }

    #[test]
    fn the_translated_pictures_folder_is_found() {
        let home = Path::new("/home/u");
        let dirs = "# This file is written by xdg-user-dirs-update\n\
                    XDG_DESKTOP_DIR=\"$HOME/Schreibtisch\"\n\
                    XDG_PICTURES_DIR=\"$HOME/Bilder\"\n\
                    XDG_VIDEOS_DIR=\"/mnt/filme\"\n\
                    XDG_MUSIC_DIR=\"$HOME/\"\n";
        let find = |key| parse_user_dir(dirs, key, home);
        assert_eq!(find("XDG_PICTURES_DIR"), Some("/home/u/Bilder".into()));
        assert_eq!(find("XDG_VIDEOS_DIR"), Some("/mnt/filme".into()));
        // Switched off, or not mentioned: the caller falls back to its own default.
        assert_eq!(find("XDG_MUSIC_DIR"), None);
        assert_eq!(find("XDG_DOCUMENTS_DIR"), None);
        assert_eq!(
            parse_user_dir("XDG_PICTURES_DIR=\"\"", "XDG_PICTURES_DIR", home),
            None
        );
    }

    /// Every pixel an annotation paints must lie inside `annotation_bounds`, or the overlay
    /// leaves trails behind while it is being drawn.
    #[test]
    fn annotation_bounds_cover_painted_pixels() {
        let red = Color::rgba(230, 40, 40, 255);
        let anns = [
            Annotation::Arrow {
                x0: 40.0,
                y0: 150.0,
                x1: 160.0,
                y1: 60.0,
                color: red,
            },
            Annotation::Arrow {
                x0: 160.0,
                y0: 100.0,
                x1: 50.0,
                y1: 100.0,
                color: red,
            },
            Annotation::Rect {
                x0: 30.0,
                y0: 30.0,
                x1: 120.0,
                y1: 90.0,
                color: red,
            },
            Annotation::Highlight {
                x0: 70.0,
                y0: 40.0,
                x1: 20.0,
                y1: 140.0,
                color: red,
            },
            Annotation::Freehand {
                points: vec![(20.0, 20.0), (90.0, 160.0), (170.0, 30.0)],
                color: red,
            },
        ];
        for (sx, sy) in [(1.0, 1.0), (1.5, 1.5), (2.0, 2.0)] {
            for ann in &anns {
                let mut canvas = Canvas::new(400, 400).unwrap();
                render_annotations(&mut canvas, std::slice::from_ref(ann), 0.0, 0.0, sx, sy);
                let (bx, by, bw, bh) = annotation_bounds(ann, 0.0, 0.0, sx, sy).unwrap();
                let data = canvas.as_rgba_bytes();
                for y in 0..400i32 {
                    for x in 0..400i32 {
                        let a = data[((y * 400 + x) * 4 + 3) as usize];
                        let inside = x >= bx && x < bx + bw && y >= by && y < by + bh;
                        assert!(
                            a == 0 || inside,
                            "{ann:?} at scale {sx} painted ({x},{y}) outside {:?}",
                            (bx, by, bw, bh)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn formats_even_region_geometry_for_video_codecs() {
        let (x, y, w, h, geom) = format_even_region_geometry(10, 20, 301, 205);
        assert_eq!((x, y, w, h), (10, 20, 300, 204));
        assert_eq!(geom, "10,20 300x204");
    }

    fn out(name: &str, w: i32, h: i32, lw: i32, lh: i32, x: i32, primary: bool) -> OutputInfo {
        serde_json::from_value(serde_json::json!({
            "name": name, "width": w, "height": h, "logical_width": lw, "logical_height": lh,
            "x": x, "y": 0, "scale": w as f32 / lw as f32, "refresh_mhz": 60000, "primary": primary
        }))
        .unwrap()
    }

    fn frame_of(outs: &[OutputInfo], name: &str, w: u32, h: u32) -> CapturedFrame {
        CapturedFrame {
            width: w,
            height: h,
            rgba: Vec::new(),
            output: find_frame_output(outs, Some(name), w, h),
            window: None,
        }
    }

    #[test]
    fn converts_frame_selection_to_global_logical_coordinates() {
        // Laptop 2880x1800 @2x left, external 1920x1080 @1x to its right.
        let outs = vec![
            out("eDP-1", 2880, 1800, 1440, 900, 0, true),
            out("DP-1", 1920, 1080, 1920, 1080, 1440, false),
        ];
        // Selection on the laptop frame: physical -> logical (halved).
        assert_eq!(
            frame_of(&outs, "eDP-1", 2880, 1800).selection_to_global_logical((200, 100, 800, 400)),
            (100, 50, 400, 200)
        );
        // Selection on the external frame: shifted by its position.
        assert_eq!(
            frame_of(&outs, "DP-1", 1920, 1080).selection_to_global_logical((10, 20, 300, 200)),
            (1450, 20, 300, 200)
        );
    }

    #[test]
    fn a_named_capture_does_not_move_to_another_monitor_with_the_same_size() {
        let screens = [out("DP-1", 1920, 1080, 1920, 1080, 0, true)];
        assert!(find_frame_output(&screens, Some("DP-2"), 1920, 1080).is_none());
        assert_eq!(
            find_frame_output(&screens, None, 1920, 1080).unwrap().name,
            "DP-1"
        );
    }

    #[test]
    fn a_recording_requires_the_original_output_layout() {
        let mut screens = [out("DP-2", 1920, 1080, 1920, 1080, 1920, false)];
        let frame = frame_of(&screens, "DP-2", 1920, 1080);
        assert!(frame.recording_layout_unchanged(&screens));
        assert!(!frame.recording_layout_unchanged(&[]));
        screens[0].x = 0;
        assert!(!frame.recording_layout_unchanged(&screens));
        screens[0].x = 1920;
        screens[0].transform = vexel_protocol::OutputTransform::Rotate180;
        assert!(!frame.recording_layout_unchanged(&screens));
    }

    #[test]
    fn a_recorded_region_ends_on_the_shown_monitor_after_rounding() {
        let screens = [out("eDP-1", 2880, 1800, 1440, 900, -1440, true)];
        let frame = frame_of(&screens, "eDP-1", 2880, 1800);
        for (x, y, w, h) in [(1, 1, 2879, 1799), (2875, 1795, 5, 5), (1, 1, 2880, 1800)] {
            let (x, y, w, h) = frame.selection_to_global_logical((x, y, w, h));
            let (_, _, w, h, _) = format_even_region_geometry(x, y, w, h);
            assert!(x >= -1440 && x + w as i32 <= 0, "x={x}, w={w}");
            assert!(y >= 0 && y + h as i32 <= 900, "y={y}, h={h}");
        }
    }

    #[test]
    fn a_selection_stays_on_the_monitor_shown_when_both_have_the_same_size() {
        let outs = vec![
            out("DP-1", 1920, 1080, 1920, 1080, 0, true),
            out("DP-2", 1920, 1080, 1920, 1080, 1920, false),
        ];
        assert_eq!(
            frame_of(&outs, "DP-2", 1920, 1080).selection_to_global_logical((10, 20, 300, 200)),
            (1930, 20, 300, 200)
        );
        assert_eq!(
            frame_of(&outs, "DP-1", 1920, 1080).selection_to_global_logical((10, 20, 300, 200)),
            (10, 20, 300, 200)
        );
    }

    #[test]
    fn the_window_button_selects_the_window_in_use_on_the_monitor_shown() {
        let reply = |window: serde_json::Value| {
            let line = serde_json::json!({
                "jsonrpc": "2.0", "id": 1,
                "result": { "queued": "/run/x", "output": "DP-2", "window": window }
            });
            parse_capture_reply(&line.to_string()).unwrap()
        };
        // As sent by vexel-wm: the overlay is about to take the focus, so `focused` says nothing.
        let win = serde_json::json!({
            "id": 7, "app_id": "a", "title": "t", "output": "DP-2", "desktop": 1,
            "focused": false, "minimized": false, "snap": null,
            "x": 2020, "y": 50, "width": 400, "height": 300
        });
        let outs = vec![
            out("DP-1", 1920, 1080, 1920, 1080, 0, true),
            out("DP-2", 3840, 2160, 1920, 1080, 1920, false),
        ];
        let (name, window) = reply(win);
        let mut frame = frame_of(&outs, name.as_deref().unwrap(), 3840, 2160);
        frame.window = window;
        assert_eq!(
            frame.window_selection(),
            Some((200.0, 100.0, 1000.0, 700.0))
        );

        // No window there: nothing to select, rather than some box in the middle.
        frame.window = reply(serde_json::Value::Null).1;
        assert_eq!(frame.window_selection(), None);
        // An answer without the names (or none at all) is no error.
        assert!(parse_capture_reply("").unwrap().0.is_none());
    }

    #[test]
    fn recording_handover_is_exclusive_and_a_failed_stop_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("recording.pid");
        let first = lock_recording(&marker).unwrap();
        assert!(lock_recording(&marker).is_err());
        assert_eq!(active_recording(&marker).unwrap(), None);
        write_pidfile(&marker, "42\nvideo.mp4\n").unwrap();
        assert!(write_pidfile(&marker, "43\nother.mp4\n").is_err());
        assert!(
            signal_and_clear(&marker, || Err(std::io::ErrorKind::PermissionDenied.into())).is_err()
        );
        assert_eq!(fs::read_to_string(&marker).unwrap(), "42\nvideo.mp4\n");
        drop(first);
        let _second = lock_recording(&marker).unwrap();
        signal_and_clear(&marker, || Ok(())).unwrap();
        assert!(!marker.exists());
        write_pidfile(&marker, "1\nold.mp4\n").unwrap();
        assert_eq!(active_recording(&marker).unwrap(), None);
        assert!(!marker.exists());
    }

    #[test]
    fn a_recorder_that_ignores_sigint_remains_controllable() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("recording.pid");
        for (trap, exits) in [("", false), ("exit 0", true)] {
            // Only signal our own child. Keep it alive on stdin until interrupted.
            let script = format!(
                "trap '{trap}' INT; printf wf-recorder >/proc/self/comm; echo ready; read answer"
            );
            let mut child = Command::new("sh")
                .args(["-c", &script, "sh", "-f", "test.mp4"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line.trim(), "ready");
            let pid = child.id();
            write_pidfile(&marker, &format!("{pid}\ntest.mp4\n")).unwrap();
            let timeout = if exits {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(50)
            };
            assert!(finish_recorder(pid, "other.mp4", timeout).is_err());
            let result = signal_and_clear(&marker, || finish_recorder(pid, "test.mp4", timeout));
            if exits {
                result.unwrap();
                assert!(!marker.exists());
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
                assert_eq!(
                    active_recording(&marker).unwrap(),
                    Some((pid, "test.mp4".into()))
                );
                fs::remove_file(&marker).unwrap();
            }
            child.wait().unwrap();
        }
    }

    #[test]
    fn pidfile_parsing_rejects_garbage_and_init() {
        assert_eq!(
            parse_recording_pidfile("4242\n/home/u/Videos/a.mp4\n"),
            Some((4242, "/home/u/Videos/a.mp4".into()))
        );
        assert_eq!(parse_recording_pidfile("1\nx\n"), None);
        assert_eq!(parse_recording_pidfile("abc\n"), None);
        // Our own test process is not a recorder, so it must never be signalled.
        assert!(!pid_is_recorder(std::process::id(), "video.mp4").unwrap());
        assert_eq!(parse_recording_pidfile("4294967295\nx\n"), None);
        assert_eq!(parse_recording_pidfile("42\n"), None);
        assert!(comm_is_recorder("wf-recorder\n"));
        assert!(comm_is_recorder("wl-screenrec"));
        // Nix wrapper names as the kernel reports them (15 bytes).
        assert!(comm_is_recorder(".wf-recorder-wr"));
        assert!(comm_is_recorder(".wl-screenrec-w"));
        assert!(!comm_is_recorder("bash"));
        assert!(!comm_is_recorder(".wf"));
    }

    #[test]
    fn rejects_bogus_frame_dimensions_and_explicit_capture_errors() {
        for (w, h) in [(0u32, 1u32), (1, 0), (1, 1), (u32::MAX, u32::MAX)] {
            let bytes = [*b"VXSH", w.to_le_bytes(), h.to_le_bytes()].concat();
            assert!(decode_vxsh(bytes).is_err());
        }
        let reply = IpcResponse::err(1, -32000, "queue full");
        assert_eq!(
            parse_capture_reply(&serde_json::to_string(&reply).unwrap()).unwrap_err(),
            "queue full"
        );
    }

    #[test]
    fn png_crops_preserve_exact_pixels_and_alpha() {
        let mut frame = CapturedFrame {
            width: 3,
            height: 3,
            rgba: (1..=36).collect(),
            output: None,
            window: None,
        };
        for (x, y, w, h, expected) in [
            (0, 0, 3, 3, frame.rgba.clone()),
            (0, 1, 3, 2, frame.rgba[12..].to_vec()),
            (
                1,
                1,
                1,
                2,
                [&frame.rgba[16..20], &frame.rgba[28..32]].concat(),
            ),
        ] {
            let png = encode_cropped_png(&frame, x, y, w, h, &[]).unwrap();
            let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
            assert_eq!(decoded.dimensions(), (w, h));
            assert_eq!(decoded.into_raw(), expected);
        }
        frame.rgba.pop();
        assert!(encode_cropped_png(&frame, 0, 0, 3, 3, &[]).is_err());
    }

    #[test]
    fn decodes_vxsh_and_exports_annotated_png() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"VXSH");
        raw.extend_from_slice(&16u32.to_le_bytes());
        raw.extend_from_slice(&16u32.to_le_bytes());
        raw.extend(std::iter::repeat_n(120u8, 16 * 16 * 4));

        let allocation = raw.as_ptr();
        let frame = decode_vxsh(raw).expect("valid VXSH");
        assert_eq!(frame.rgba.as_ptr(), allocation);
        assert_eq!(frame.width, 16);
        assert_eq!(frame.height, 16);

        let anns = vec![
            Annotation::Rect {
                x0: 2.0,
                y0: 2.0,
                x1: 12.0,
                y1: 12.0,
                color: Color::rgba(239, 68, 68, 255),
            },
            Annotation::Blur {
                x0: 4.0,
                y0: 4.0,
                x1: 10.0,
                y1: 10.0,
                block_size: 4,
            },
        ];
        let png = encode_cropped_png(&frame, 1, 1, 14, 14, &anns).expect("valid PNG");
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");

        // Verify mosaic pixelation averages alternating black/white pixels inside box and preserves outside
        let mut canvas = Canvas::new(8, 8).unwrap();
        let bytes = canvas.as_rgba_bytes_mut();
        for y in 0..8usize {
            for x in 0..8usize {
                let off = (y * 8 + x) * 4;
                let v = if (x + y) % 2 == 0 { 200 } else { 40 };
                bytes[off..off + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        apply_pixelate_rect(&mut canvas, 0, 0, 4, 4, 4);
        let out = canvas.as_rgba_bytes();
        // Inside 4x4 block: averaged (200+40)/2 = 120
        assert_eq!(out[0], 120);
        assert_eq!(out[(3 * 8 + 3) * 4], 120);
        // Outside (7, 7): unchanged (200)
        assert_eq!(out[(7 * 8 + 7) * 4], 200);
    }
}
