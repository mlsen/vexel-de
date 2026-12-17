//! Content previews for the quick look dialog (Space) and the preview panel (F9):
//! images scaled to fit, the beginning of text files, folder summaries, and for
//! other types the freedesktop thumbnail if one can be made.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::thumbs::{is_thumbnailable_name, ThumbBitmap};

/// Longest text excerpt read from a file.
const TEXT_BYTES: usize = 24 * 1024;
const TEXT_LINES: usize = 400;

#[derive(Debug)]
pub enum Content {
    Image(ThumbBitmap),
    Text {
        text: String,
        truncated: bool,
    },
    Dir {
        files: usize,
        dirs: usize,
    },
    /// Nothing to show beyond the metadata.
    None,
}

/// A preview that loads on a background thread; `content()` is `None` until ready.
#[derive(Clone)]
pub struct Preview {
    pub path: PathBuf,
    cell: Arc<OnceLock<Content>>,
}

impl Preview {
    pub fn load(path: PathBuf, max_px: u32) -> Self {
        let cell = Arc::new(OnceLock::new());
        let (p, c) = (path.clone(), cell.clone());
        let _ = std::thread::Builder::new()
            .name("vexel-preview".into())
            .spawn(move || {
                let _ = c.set(load_content(&p, max_px));
            });
        Self { path, cell }
    }

    pub fn content(&self) -> Option<&Content> {
        self.cell.get()
    }
}

/// Whether the MIME type (or one of its parents) is text.
pub fn is_text(path: &Path) -> bool {
    let db = crate::mime::MimeDb::global();
    let mime = db.type_for_path(path);
    db.with_parents(&mime).iter().any(|m| {
        m == "text/plain"
            || m.starts_with("text/")
            || matches!(
                m.as_str(),
                "application/json"
                    | "application/xml"
                    | "application/x-shellscript"
                    | "application/toml"
                    | "application/x-yaml"
                    | "application/javascript"
            )
    })
}

fn read_text(path: &Path) -> Option<(String, bool)> {
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; TEXT_BYTES];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    buf.truncate(n);
    if buf.contains(&0) {
        return None;
    }
    let mut truncated = n == TEXT_BYTES;
    // Cut at a char boundary.
    let text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            let mut b = e.into_bytes();
            b.truncate(valid);
            String::from_utf8(b).ok()?
        }
    };
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > TEXT_LINES {
        lines.truncate(TEXT_LINES);
        truncated = true;
    }
    Some((lines.join("\n").replace('\t', "    "), truncated))
}

fn load_content(path: &Path, max_px: u32) -> Content {
    let Ok(meta) = fs::metadata(path) else {
        return Content::None;
    };
    if meta.is_dir() {
        let (mut files, mut dirs) = (0, 0);
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    dirs += 1;
                } else {
                    files += 1;
                }
            }
        }
        return Content::Dir { files, dirs };
    }
    if !meta.is_file() {
        // FIFOs and devices: reading would block (or never end).
        return Content::None;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if is_thumbnailable_name(&name) {
        if let Some(img) = crate::thumbs::decode_image_max(path, max_px) {
            return Content::Image(img);
        }
    }
    if is_text(path) {
        if let Some((text, truncated)) = read_text(path) {
            return Content::Text { text, truncated };
        }
    }
    if let Some(img) = crate::xdg_thumbs::external_thumbnail(path, &meta, max_px.min(512)) {
        let (width, height) = img.dimensions();
        return Content::Image(ThumbBitmap {
            width,
            height,
            rgba: img.into_raw(),
        });
    }
    Content::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_excerpt_and_binary() {
        let base = std::env::temp_dir().join(format!("vexel-preview-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let t = base.join("a.txt");
        fs::write(&t, "eins\n\tzwei\n").unwrap();
        assert_eq!(read_text(&t), Some(("eins\n    zwei".to_string(), false)));
        let b = base.join("b.bin");
        fs::write(&b, [0u8, 1, 2, 3]).unwrap();
        assert_eq!(read_text(&b), None);
        match load_content(&base, 256) {
            Content::Dir { files, dirs } => assert_eq!((files, dirs), (2, 0)),
            other => panic!("{other:?}"),
        }
        let _ = fs::remove_dir_all(&base);
    }
}
