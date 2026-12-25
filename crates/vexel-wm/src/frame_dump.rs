//! Write IPC screenshots and previews without copying an entire frame into a second Vec.

use std::io::{self, BufWriter, Write};
use std::path::Path;

/// Publish only complete VXSH files. A cancelled request may already have removed the
/// parent directory, so never recreate it. Each writer owns its staging file.
pub fn write_vxsh(path: &Path, w: u32, h: u32, rgba: &[u8], flip_y: bool) -> io::Result<()> {
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| n > 0 && n <= rgba.len())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    tmp.write_all(b"VXSH")?;
    tmp.write_all(&w.to_le_bytes())?;
    tmp.write_all(&h.to_le_bytes())?;
    let pixels = &rgba[..len];
    if flip_y {
        let mut writer = BufWriter::with_capacity(128 * 1024, &mut tmp);
        for row in pixels.chunks_exact(w as usize * 4).rev() {
            writer.write_all(row)?;
        }
        writer.flush()?;
    } else {
        tmp.write_all(pixels)?;
    }
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use vexel_protocol::decode_vxsh_rgba;

    #[test]
    fn publishes_private_frames_in_display_order_without_touching_sibling_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.rgba");
        let other = path.with_extension("rgba.tmp");
        fs::write(&other, "other").unwrap();
        let bytes = [1, 2, 3, 4, 5, 6, 7, 8, 9];
        for flip in [false, true] {
            write_vxsh(&path, 1, 2, &bytes, flip).unwrap();
            let file = fs::read(&path).unwrap();
            let (w, h, rgba) = decode_vxsh_rgba(&file).unwrap();
            assert_eq!((w, h), (1, 2));
            assert_eq!(file.len(), 20);
            assert_eq!(
                rgba,
                if flip {
                    &[5, 6, 7, 8, 1, 2, 3, 4]
                } else {
                    &bytes[..8]
                }
            );
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        assert_eq!(fs::read(other).unwrap(), b"other");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn failed_writes_leave_neither_partial_frames_nor_staging_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame");
        assert!(write_vxsh(&path, 1, 2, &[0; 7], true).is_err());
        assert!(write_vxsh(&path, u32::MAX, u32::MAX, &[], false).is_err());
        fs::create_dir(&path).unwrap();
        assert!(write_vxsh(&path, 1, 1, &[0; 4], false).is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
