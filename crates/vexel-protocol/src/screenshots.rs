//! Screenshot paths shared by vexel-ctl and vexel-mcp. Only publish finished images,
//! and keep compositor and QMP intermediates out of the user's chosen destination.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{decode_vxsh_rgba, qmp, IpcMethod};

fn staging_dir() -> Result<tempfile::TempDir, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|s| !s.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from);
    // QEMU creates the dump itself and can have a permissive umask.
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(runtime)
        .map_err(|e| format!("cannot prepare screenshot directory: {e}"))
}

fn save_png(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let write = || -> io::Result<()> {
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(bytes)?;
        file.persist(dest)?;
        Ok(())
    };
    write().map_err(|e| format!("failed writing {}: {e}", dest.display()))
}

fn encode(w: u32, h: u32, color: png::ColorType, pixels: &[u8]) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, w, h);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(pixels).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Ask the compositor for a frame. A late reply cannot overwrite a subsequent capture.
pub fn capture_wm_png(
    dest: &Path,
    timeout_ms: u64,
    request: impl FnOnce(IpcMethod) -> Result<(), String>,
) -> Result<(u32, u32, Vec<u8>), String> {
    let dir = staging_dir()?;
    let path = dir.path().join("frame.vxsh");
    request(IpcMethod::CaptureScreen {
        path: path.to_str().ok_or("invalid screenshot path")?.to_owned(),
        output: None,
    })?;
    let start = Instant::now();
    let timeout = Duration::from_millis(timeout_ms.max(100));
    let raw = loop {
        match fs::read(&path) {
            Ok(raw) => break raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read capture dump: {e}")),
        }
        if start.elapsed() >= timeout {
            return Err(format!(
                "timed out after {}ms waiting for vexel-wm frame capture",
                timeout.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(dir);
    let (width, height, rgba) = decode_vxsh_rgba(&raw)?;
    let bytes = encode(width, height, png::ColorType::Rgba, rgba)?;
    save_png(dest, &bytes)?;
    Ok((width, height, bytes))
}

fn check_png(bytes: &[u8]) -> Result<(), String> {
    png::Decoder::new(bytes)
        .read_info()
        .and_then(|mut reader| reader.finish())
        .map_err(|e| format!("invalid VM PNG: {e}"))
}

fn capture_qmp(
    mut dump: impl FnMut(&Path, &str) -> Result<(), String>,
) -> Result<(Vec<u8>, &'static str), String> {
    let dir = staging_dir()?;
    let path = dir.path().join("frame.png");
    if dump(&path, "png").is_ok() {
        let bytes = fs::read(&path).map_err(|e| format!("cannot read VM PNG: {e}"))?;
        if check_png(&bytes).is_ok() {
            return Ok((bytes, "png"));
        }
    }
    // Older QEMU builds only support P6. Never use dest.with_extension("ppm"):
    // the user may have a file by that name already.
    let path = dir.path().join("frame.ppm");
    dump(&path, "ppm")?;
    let ppm = fs::read(path).map_err(|e| format!("cannot read VM PPM: {e}"))?;
    let (width, height, rgb) = qmp::decode_ppm_p6_rgb(&ppm)?;
    Ok((encode(width, height, png::ColorType::Rgb, rgb)?, "ppm->png"))
}

/// Try QMP first, then the compositor inside the guest for GL-backed scanouts.
pub fn capture_vm_png(socket: &Path, dest: &Path) -> Result<(Vec<u8>, &'static str), String> {
    let (png, mode) =
        capture_qmp(|path, format| qmp::qmp_screendump(socket, path, format).map(|_| ())).or_else(
            |qmp_err| {
                qmp::vm_ssh_screenshot_png(socket)
                    .and_then(|png| {
                        check_png(&png)?;
                        Ok((png, "ssh:vexel-ctl"))
                    })
                    .map_err(|ssh_err| format!("QMP screendump failed ({qmp_err}); {ssh_err}"))
            },
        )?;
    save_png(dest, &png)?;
    Ok((png, mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn failed_capture_preserves_existing_destination_and_cleans_up_late_replies() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("screen.png");
        fs::write(&dest, "original").unwrap();
        let mut staging = String::new();
        let result = capture_wm_png(&dest, 100, |method| {
            let IpcMethod::CaptureScreen { path, .. } = method else {
                unreachable!()
            };
            staging = path;
            fs::write(&staging, "bad header").unwrap();
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(dest).unwrap(), b"original");
        assert!(fs::write(staging, "late").is_err());
    }

    #[test]
    fn captures_are_private_and_never_follow_a_destination_link() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("screen.png");
        let other = dest.with_extension("ppm");
        fs::write(&other, "other").unwrap();
        symlink(&other, &dest).unwrap();
        let (w, h, png) = capture_wm_png(&dest, 100, |method| {
            let IpcMethod::CaptureScreen { path, .. } = method else {
                unreachable!()
            };
            fs::write(
                path,
                [
                    *b"VXSH",
                    1u32.to_le_bytes(),
                    1u32.to_le_bytes(),
                    [4, 5, 6, 255],
                ]
                .concat(),
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(qmp::png_dimensions(&png), Some((w, h)));
        assert_eq!(fs::read(&dest).unwrap(), png);
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(fs::read(other).unwrap(), b"other");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn qmp_converts_ppm_and_removes_all_staging_files() {
        let mut staging = PathBuf::new();
        let (png, mode) = capture_qmp(|path, format| {
            staging = path.parent().unwrap().to_owned();
            assert_eq!(
                fs::metadata(&staging).unwrap().permissions().mode() & 0o777,
                0o700
            );
            if format == "png" {
                fs::write(path, "incomplete").unwrap();
                return Err("unsupported".into());
            }
            fs::write(path, b"P6\n2 1\n255\nabcxyz").unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(mode, "ppm->png");
        assert_eq!(qmp::png_dimensions(&png), Some((2, 1)));
        assert!(check_png(&png[..png.len() - 12]).is_err());
        assert!(!staging.exists());
        let (direct, mode) = capture_qmp(|path, format| {
            assert_eq!(format, "png");
            fs::write(path, &png).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(mode, "png");
        assert_eq!(direct, png);
    }
}
