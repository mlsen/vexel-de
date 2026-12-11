use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use image::{ImageFormat, RgbaImage};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{Canvas, Color};

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Select,
    Rect,
    Arrow,
    Highlight,
    Freehand,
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
}

pub fn decode_vxsh(bytes: &[u8]) -> Result<CapturedFrame, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"VXSH" {
        return Err("Ungültiges VXSH-Screenshot-Format".into());
    }
    let width = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let height = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
    if bytes.len() < 12 + expected || width == 0 || height == 0 {
        return Err("Unvollständiger Screenshot-Buffer".into());
    }
    Ok(CapturedFrame {
        width,
        height,
        rgba: bytes[12..12 + expected].to_vec(),
    })
}

pub fn request_wm_capture() -> Result<CapturedFrame, String> {
    let runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let dump_path = PathBuf::from(runtime).join(format!("vexel-shot-{}.rgba", std::process::id()));
    let _ = fs::remove_file(&dump_path);

    let sock = default_socket_path();
    let mut stream = UnixStream::connect(&sock)
        .map_err(|e| format!("vexel-wm IPC nicht erreichbar: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));

    let req = IpcRequest::new(
        1,
        IpcMethod::CaptureScreen {
            path: dump_path.display().to_string(),
        },
    );
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{line}").map_err(|e| e.to_string())?;
    let _ = stream.flush();

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let _ = reader.read_line(&mut resp_line);

    // Wait up to 800ms for vexel-wm's next rendered frame to atomically land the dump
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline {
        if dump_path.exists() {
            let data = fs::read(&dump_path).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&dump_path);
            return decode_vxsh(&data);
        }
        thread::sleep(Duration::from_millis(8));
    }
    Err("Timeout beim Warten auf vexel-wm Frame-Capture".into())
}

pub fn query_wm_theme() -> Option<Theme> {
    let sock = default_socket_path();
    let mut stream = UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let line = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{line}").ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    resp.result.and_then(|v| serde_json::from_value(v).ok())
}

pub fn spawn_via_wm(cmd: &str) {
    let sock = default_socket_path();
    if let Ok(mut stream) = UnixStream::connect(sock) {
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

pub fn default_screenshot_path() -> PathBuf {
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let dir = PathBuf::from(home).join("Pictures/Screenshots");
    let _ = fs::create_dir_all(&dir);

    let mut now: libc::time_t = 0;
    unsafe { libc::time(&mut now) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };

    let name = format!(
        "vexel-{:04}{:02}{:02}-{:02}{:02}{:02}.png",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    dir.join(name)
}

/// Draws all annotations onto `canvas`, translating from source coordinates by `(ox, oy)` and scaling by `scale`.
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
            Annotation::Rect { x0, y0, x1, y1, color } => {
                let rx = (x0.min(*x1) - ox) * sx;
                let ry = (y0.min(*y1) - oy) * sy;
                let rw = ((x1 - x0).abs() * sx).max(2.0);
                let rh = ((y1 - y0).abs() * sy).max(2.0);
                canvas.stroke_rounded_rect(rx, ry, rw, rh, 2.0, stroke, *color);
            }
            Annotation::Highlight { x0, y0, x1, y1, color } => {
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
            Annotation::Arrow { x0, y0, x1, y1, color } => {
                let ax0 = (*x0 - ox) * sx;
                let ay0 = (*y0 - oy) * sy;
                let ax1 = (*x1 - ox) * sx;
                let ay1 = (*y1 - oy) * sy;
                draw_thick_line(canvas, ax0, ay0, ax1, ay1, stroke, *color);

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
                    draw_thick_line(canvas, ax1, ay1, lx, ly, stroke, *color);
                    draw_thick_line(canvas, ax1, ay1, rx, ry, stroke, *color);
                }
            }
            Annotation::Freehand { points, color } => {
                for pair in points.windows(2) {
                    let (p0, p1) = (pair[0], pair[1]);
                    draw_thick_line(
                        canvas,
                        (p0.0 - ox) * sx,
                        (p0.1 - oy) * sy,
                        (p1.0 - ox) * sx,
                        (p1.1 - oy) * sy,
                        stroke,
                        *color,
                    );
                }
            }
        }
    }
}

fn draw_thick_line(canvas: &mut Canvas, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, color: Color) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    let r = (thickness * 0.5).max(1.0);
    let d = (r * 2.0).round() as i32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let px = (x0 + dx * t - r).round() as i32;
        let py = (y0 + dy * t - r).round() as i32;
        canvas.fill_rect_fast(px, py, d, d, color);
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
    let x = crop_x.min(frame.width.saturating_sub(1));
    let y = crop_y.min(frame.height.saturating_sub(1));
    let w = crop_w.clamp(1, frame.width - x);
    let h = crop_h.clamp(1, frame.height - y);

    let mut canvas = Canvas::new(w, h).ok_or_else(|| "Konnte Export-Canvas nicht anlegen".to_string())?;
    let mut cropped = vec![0u8; (w * h * 4) as usize];
    for row in 0..h {
        let src_off = (((y + row) * frame.width + x) * 4) as usize;
        let dst_off = (row * w * 4) as usize;
        let row_bytes = (w * 4) as usize;
        cropped[dst_off..dst_off + row_bytes]
            .copy_from_slice(&frame.rgba[src_off..src_off + row_bytes]);
    }
    canvas.draw_rgba_scaled(&cropped, w, h, 0, 0, w as i32, h as i32);
    render_annotations(&mut canvas, annotations, x as f32, y as f32, 1.0, 1.0);

    // Un-premultiply RGBA for clean PNG output
    let premul = canvas.as_rgba_bytes();
    let mut straight = vec![0u8; premul.len()];
    for (s, d) in premul.as_chunks::<4>().0.iter().zip(straight.as_chunks_mut::<4>().0.iter_mut()) {
        let a = s[3];
        if a == 255 || a == 0 {
            *d = *s;
        } else {
            let af = a as f32 / 255.0;
            d[0] = ((s[0] as f32 / af).round()).min(255.0) as u8;
            d[1] = ((s[1] as f32 / af).round()).min(255.0) as u8;
            d[2] = ((s[2] as f32 / af).round()).min(255.0) as u8;
            d[3] = a;
        }
    }

    let img = RgbaImage::from_raw(w, h, straight)
        .ok_or_else(|| "Fehler beim Erstellen des PNG-Bildes".to_string())?;
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)
        .map_err(|e| format!("PNG-Encoding fehlgeschlagen: {e}"))?;
    Ok(buf.into_inner())
}

pub fn save_png_file(path: &Path, png_bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("png.tmp");
    fs::write(&tmp, png_bytes).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> bool {
    // Primary path: write to temp PNG & hand directly to vexel-wm server-side clipboard (zero ghost window!)
    let runtime = env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    let clip_png = PathBuf::from(runtime).join("vexel-shot-clip.png");
    if fs::write(&clip_png, png_bytes).is_ok() {
        let sock = default_socket_path();
        if let Ok(mut stream) = UnixStream::connect(&sock) {
            let req = IpcRequest::new(
                3,
                IpcMethod::SetClipboard {
                    text: None,
                    png_path: Some(clip_png.display().to_string()),
                },
            );
            if let Ok(line) = serde_json::to_string(&req) {
                if writeln!(stream, "{line}").is_ok() {
                    let _ = stream.flush();
                    // Also record screenshot directly in vexel-clip history
                    let clip_bin = env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(|d| d.join("vexel-clip")))
                        .filter(|p| p.exists())
                        .unwrap_or_else(|| PathBuf::from("vexel-clip"));
                    if let Ok(mut child) = Command::new(&clip_bin)
                        .arg("--ingest-png")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(png_bytes);
                        }
                    }
                    return true;
                }
            }
        }
    }

    let Ok(mut child) = Command::new("wl-copy")
        .args(["--type", "image/png"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(png_bytes);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_vxsh_and_exports_annotated_png() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"VXSH");
        raw.extend_from_slice(&16u32.to_le_bytes());
        raw.extend_from_slice(&16u32.to_le_bytes());
        raw.extend(std::iter::repeat_n(120u8, 16 * 16 * 4));

        let frame = decode_vxsh(&raw).expect("valid VXSH");
        assert_eq!(frame.width, 16);
        assert_eq!(frame.height, 16);

        let anns = vec![Annotation::Rect {
            x0: 2.0,
            y0: 2.0,
            x1: 12.0,
            y1: 12.0,
            color: Color::rgba(239, 68, 68, 255),
        }];
        let png = encode_cropped_png(&frame, 1, 1, 14, 14, &anns).expect("valid PNG");
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
    }
}
