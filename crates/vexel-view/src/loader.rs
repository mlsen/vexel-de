use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use image::{DynamicImage, ImageFormat, RgbaImage};

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub format_label: String,
    pub rgba: Vec<u8>,
}

impl DecodedImage {
    pub fn from_dynamic(path: PathBuf, file_size: u64, format_label: String, img: DynamicImage) -> Self {
        let rgba_img = img.to_rgba8();
        let (width, height) = rgba_img.dimensions();
        Self {
            path,
            width,
            height,
            file_size,
            format_label,
            rgba: rgba_img.into_raw(),
        }
    }

    /// 90° clockwise rotation directly on RGBA pixels (instant, lossless!)
    pub fn rotate_90_cw(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let nx = h - 1 - y;
                let ny = x;
                let dst = (ny * h + nx) * 4;
                out[dst..dst + 4].copy_from_slice(&self.rgba[src..src + 4]);
            }
        }
        self.width = h as u32;
        self.height = w as u32;
        self.rgba = out;
    }

    /// 90° counter-clockwise rotation directly on RGBA pixels
    pub fn rotate_90_ccw(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let nx = y;
                let ny = w - 1 - x;
                let dst = (ny * h + nx) * 4;
                out[dst..dst + 4].copy_from_slice(&self.rgba[src..src + 4]);
            }
        }
        self.width = h as u32;
        self.height = w as u32;
        self.rgba = out;
    }

    /// Horizontal mirror (left <-> right)
    pub fn flip_horizontal(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        for y in 0..h {
            let row = y * w;
            for x in 0..(w / 2) {
                let a = (row + x) * 4;
                let b = (row + (w - 1 - x)) * 4;
                for c in 0..4 {
                    self.rgba.swap(a + c, b + c);
                }
            }
        }
    }

    /// Vertical mirror (top <-> bottom)
    pub fn flip_vertical(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        let row_bytes = w * 4;
        for y in 0..(h / 2) {
            let top = y * row_bytes;
            let bot = (h - 1 - y) * row_bytes;
            for i in 0..row_bytes {
                self.rgba.swap(top + i, bot + i);
            }
        }
    }

    /// Atomically saves the edited RGBA image to `dst` in its matching format (PNG/JPEG/WebP/BMP/TIFF).
    pub fn save_to(&self, dst: &Path) -> Result<u64, String> {
        let rgba_img = RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .ok_or_else(|| "ungültige Bilddimensionen".to_string())?;
        let dyn_img = DynamicImage::ImageRgba8(rgba_img);

        let fmt = ImageFormat::from_path(dst).unwrap_or(ImageFormat::Png);
        let tmp_name = format!(
            ".{}.vexel-tmp",
            dst.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "image".into())
        );
        let tmp_path = dst.with_file_name(tmp_name);

        let save_res = match fmt {
            ImageFormat::Jpeg => {
                // JPEG does not support alpha -> convert cleanly to RGB8
                let rgb = dyn_img.to_rgb8();
                rgb.save_with_format(&tmp_path, ImageFormat::Jpeg)
            }
            ImageFormat::Png
            | ImageFormat::Bmp
            | ImageFormat::Tiff
            | ImageFormat::WebP
            | ImageFormat::Gif => dyn_img.save_with_format(&tmp_path, fmt),
            _ => dyn_img.save_with_format(&tmp_path, ImageFormat::Png),
        };

        if let Err(err) = save_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Speichern fehlgeschlagen: {err}"));
        }

        fs::rename(&tmp_path, dst).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("Umbenennen fehlgeschlagen: {e}")
        })?;

        let new_size = fs::metadata(dst).map(|m| m.len()).unwrap_or(0);
        Ok(new_size)
    }
}

pub fn is_supported_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff"
    )
}

/// Scans the directory containing `target` (or `target` itself if it's a directory) and returns
/// `(sorted_image_paths, active_index)`.
pub fn scan_folder_images(target: &Path) -> (Vec<PathBuf>, usize) {
    let (dir, focus_file) = if target.is_dir() {
        (target.to_path_buf(), None)
    } else {
        (
            target
                .parent()
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| PathBuf::from(".")),
            Some(target.to_path_buf()),
        )
    };

    let mut list: Vec<PathBuf> = fs::read_dir(&dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_supported_image_path(p))
        .collect();

    list.sort_by(|a, b| {
        let an = a
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let bn = b
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        an.cmp(&bn)
    });

    let active_idx = focus_file
        .and_then(|f| {
            let canon = fs::canonicalize(&f).unwrap_or(f.clone());
            list.iter().position(|p| {
                p == &f || fs::canonicalize(p).ok().as_ref() == Some(&canon)
            })
        })
        .unwrap_or(0);

    (list, active_idx)
}

pub fn decode_image_file(path: &Path) -> Result<DecodedImage, String> {
    let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let fmt_lbl = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "IMG".into());
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("Datei nicht lesbar: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("Format unbekannt: {e}"))?;
    let img = reader
        .decode()
        .map_err(|e| format!("Dekodieren fehlgeschlagen: {e}"))?;
    Ok(DecodedImage::from_dynamic(
        path.to_path_buf(),
        file_size,
        fmt_lbl,
        img,
    ))
}

pub fn edited_copy_path(original: &Path) -> PathBuf {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    let ext = original
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_else(|| ".png".into());
    let first = parent.join(format!("{stem}_edited{ext}"));
    if !first.exists() {
        return first;
    }
    for i in 2..1000 {
        let next = parent.join(format!("{stem}_edited_{i}{ext}"));
        if !next.exists() {
            return next;
        }
    }
    parent.join(format!("{stem}_copy{ext}"))
}

/// High-Performance Background Prefetcher & LRU Cache so ← / → zapping is instantaneous (< 2ms)!
pub struct ImagePrefetcher {
    req_tx: Sender<PathBuf>,
    res_rx: Receiver<(PathBuf, Result<Arc<DecodedImage>, String>)>,
    cache: HashMap<PathBuf, Arc<DecodedImage>>,
    lru: VecDeque<PathBuf>,
    in_flight: HashMap<PathBuf, ()>,
    max_entries: usize,
}

impl ImagePrefetcher {
    pub fn spawn(max_entries: usize) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<PathBuf>();
        let (res_tx, res_rx) = mpsc::channel::<(PathBuf, Result<Arc<DecodedImage>, String>)>();

        let _ = thread::Builder::new()
            .name("vexel-img-decode".into())
            .spawn(move || {
                while let Ok(path) = req_rx.recv() {
                    let res = decode_image_file(&path).map(Arc::new);
                    if res_tx.send((path, res)).is_err() {
                        break;
                    }
                }
            });

        Self {
            req_tx,
            res_rx,
            cache: HashMap::new(),
            lru: VecDeque::new(),
            in_flight: HashMap::new(),
            max_entries: max_entries.max(3),
        }
    }

    pub fn get_cached(&mut self, path: &Path) -> Option<Arc<DecodedImage>> {
        let img = self.cache.get(path)?.clone();
        self.lru.retain(|p| p != path);
        self.lru.push_back(path.to_path_buf());
        Some(img)
    }

    pub fn invalidate(&mut self, path: &Path) {
        self.cache.remove(path);
        self.lru.retain(|p| p != path);
    }

    pub fn update_cached(&mut self, img: DecodedImage) {
        let path = img.path.clone();
        self.insert(path, Arc::new(img));
    }

    pub fn request_prefetch(&mut self, path: &Path) {
        if self.cache.contains_key(path) || self.in_flight.contains_key(path) {
            return;
        }
        self.in_flight.insert(path.to_path_buf(), ());
        let _ = self.req_tx.send(path.to_path_buf());
    }

    /// Drains finished background decodes and returns paths that arrived.
    pub fn drain_ready(&mut self) -> Vec<(PathBuf, Result<Arc<DecodedImage>, String>)> {
        let mut arrived = Vec::new();
        while let Ok((path, res)) = self.res_rx.try_recv() {
            self.in_flight.remove(&path);
            if let Ok(ref img) = res {
                self.insert(path.clone(), img.clone());
            }
            arrived.push((path, res));
        }
        arrived
    }

    fn insert(&mut self, path: PathBuf, img: Arc<DecodedImage>) {
        self.lru.retain(|p| p != &path);
        self.lru.push_back(path.clone());
        self.cache.insert(path, img);
        while self.lru.len() > self.max_entries {
            if let Some(oldest) = self.lru.pop_front() {
                self.cache.remove(&oldest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_flips_pixels_losslessly() {
        // 2x1 image: [Red, Blue]
        let mut img = DecodedImage {
            path: PathBuf::from("test.png"),
            width: 2,
            height: 1,
            file_size: 8,
            format_label: "PNG".into(),
            rgba: vec![255, 0, 0, 255, 0, 0, 255, 255],
        };
        img.flip_horizontal();
        assert_eq!(&img.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&img.rgba[4..8], &[255, 0, 0, 255]);

        img.rotate_90_cw();
        assert_eq!((img.width, img.height), (1, 2));
        // 3 more CW rotations return to original dimensions & pixel order
        img.rotate_90_cw();
        img.rotate_90_cw();
        img.rotate_90_cw();
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(&img.rgba[0..4], &[0, 0, 255, 255]);

        img.rotate_90_ccw();
        img.rotate_90_cw();
        assert_eq!((img.width, img.height), (2, 1));
    }

    #[test]
    fn detects_supported_extensions() {
        assert!(is_supported_image_path(Path::new("/tmp/photo.PNG")));
        assert!(is_supported_image_path(Path::new("/tmp/pic.webp")));
        assert!(!is_supported_image_path(Path::new("/tmp/notes.txt")));
    }
}
