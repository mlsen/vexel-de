use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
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
    pub fn from_dynamic(
        path: PathBuf,
        file_size: u64,
        format_label: String,
        img: DynamicImage,
    ) -> Self {
        // `into_rgba8` reuses the buffer for RGBA sources and frees the source early otherwise.
        let rgba_img = img.into_rgba8();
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

    /// Crops the image in-place to the clamped rectangle `(x, y, w, h)` in pixel coordinates.
    pub fn crop(&mut self, x: u32, y: u32, w: u32, h: u32) -> bool {
        if self.width == 0 || self.height == 0 || w == 0 || h == 0 {
            return false;
        }
        let cx = x.min(self.width.saturating_sub(1));
        let cy = y.min(self.height.saturating_sub(1));
        let cw = w.min(self.width - cx);
        let ch = h.min(self.height - cy);
        if cw == 0 || ch == 0 {
            return false;
        }
        let src_stride = (self.width as usize) * 4;
        let dst_stride = (cw as usize) * 4;
        let mut out = vec![0u8; dst_stride * (ch as usize)];
        for row in 0..(ch as usize) {
            let s_off = (cy as usize + row) * src_stride + (cx as usize) * 4;
            let d_off = row * dst_stride;
            out[d_off..d_off + dst_stride].copy_from_slice(&self.rgba[s_off..s_off + dst_stride]);
        }
        self.width = cw;
        self.height = ch;
        self.rgba = out;
        true
    }

    /// Atomically saves the edited RGBA image to `dst` in its matching format (PNG/JPEG/WebP/BMP/TIFF).
    pub fn save_to(&self, dst: &Path) -> Result<u64, String> {
        let rgba_img = RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .ok_or_else(|| vexel_i18n::t("view.err_invalid_dims"))?;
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

/// Sort key of the folder list: file name, ASCII case-insensitive (the order VEXEL Files shows).
fn name_sort_key(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Scans the directory containing `target` (or `target` itself if it's a directory) and returns
/// `(sorted_image_paths, active_index)`.
///
/// A `target` file is always part of the list, also when its extension is not a known image
/// type or it does not exist: the viewer then shows that file (decoding goes by content) or
/// an error for it, never silently a different image from the same folder.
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
        // Extension first: no stat() for the files that are not images anyway.
        .filter(|p| is_supported_image_path(p) && p.is_file())
        .collect();

    list.sort_by_cached_key(|p| name_sort_key(p));

    let Some(focus) = focus_file else {
        return (list, 0);
    };
    // Every entry is a direct child of the focus file's directory, so the name identifies it
    // (no canonicalize() per entry, which cost a syscall chain per image in large folders).
    if let Some(idx) = list.iter().position(|p| p.file_name() == focus.file_name()) {
        return (list, idx);
    }
    let key = name_sort_key(&focus);
    let idx = list.partition_point(|p| name_sort_key(p) <= key);
    list.insert(idx, focus);
    (list, idx)
}

pub fn decode_image_file(path: &Path) -> Result<DecodedImage, String> {
    let file_size = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let fmt_lbl = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "IMG".into());
    const MAX_VIEW_DIM: u32 = 32_768;
    const MAX_VIEW_PIXELS: u64 = 200_000_000;
    let dim_reader = image::ImageReader::open(path)
        .map_err(|e| format!("Datei nicht lesbar: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("Format unbekannt: {e}"))?;
    let (w, h) = dim_reader
        .into_dimensions()
        .map_err(|e| format!("Bilddimensionen ungültig: {e}"))?;
    if w == 0
        || h == 0
        || w > MAX_VIEW_DIM
        || h > MAX_VIEW_DIM
        || (w as u64) * (h as u64) > MAX_VIEW_PIXELS
    {
        return Err(format!("Bild zu groß ({w}x{h})"));
    }
    let mut reader = image::ImageReader::open(path)
        .map_err(|e| format!("Datei nicht lesbar: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("Format unbekannt: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_VIEW_DIM);
    limits.max_image_height = Some(MAX_VIEW_DIM);
    limits.max_alloc = Some(1024 * 1024 * 1024);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| format!("Dekodieren fehlgeschlagen: {e}"))?;
    // Apply EXIF Orientation (tag 0x0112) so portrait smartphone JPEGs display upright!
    let orientation = parse_basic_exif(path)
        .into_iter()
        .find(|(k, _)| k == "Ausrichtung")
        .and_then(|(_, v)| v.parse::<u16>().ok())
        .unwrap_or(1);
    let mut decoded = DecodedImage::from_dynamic(path.to_path_buf(), file_size, fmt_lbl, img);
    // Orientation fix-up on the final RGBA buffer: flips (and 180° = both flips) run in place,
    // only 90° rotations need a second buffer.
    match orientation {
        2 => decoded.flip_horizontal(),
        3 => {
            decoded.flip_horizontal();
            decoded.flip_vertical();
        }
        4 => decoded.flip_vertical(),
        5 => {
            decoded.rotate_90_cw();
            decoded.flip_horizontal();
        }
        6 => decoded.rotate_90_cw(),
        7 => {
            decoded.rotate_90_ccw();
            decoded.flip_horizontal();
        }
        8 => decoded.rotate_90_ccw(),
        _ => {}
    }
    Ok(decoded)
}

/// Extracts basic EXIF metadata (Camera Make/Model, DateTime, Software, Orientation) from JPEG APP1 headers.
/// Reads only the first 128 KiB to avoid loading multi-megabyte photos on the UI thread.
pub fn parse_basic_exif(path: &Path) -> Vec<(String, String)> {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut header = [0u8; 2];
    if file.read_exact(&mut header).is_err() || header != [0xFF, 0xD8] {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(64 * 1024);
    buf.extend_from_slice(&header);
    let _ = file.take(128 * 1024).read_to_end(&mut buf);
    parse_basic_exif_bytes(&buf)
}

pub fn parse_basic_exif_bytes(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if data.len() < 16 || data[0] != 0xFF || data[1] != 0xD8 {
        return out;
    }
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            break;
        }
        let marker = data[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if seg_len < 2 || pos + 2 + seg_len > data.len() {
            break;
        }
        let payload = &data[pos + 4..pos + 2 + seg_len];
        if marker == 0xE1 && payload.starts_with(b"Exif\0\0") && payload.len() >= 14 {
            let tiff = &payload[6..];
            let le = match &tiff[0..2] {
                b"II" => true,
                b"MM" => false,
                _ => return out,
            };
            let rd16 = |off: usize| -> Option<u16> {
                let b = tiff.get(off..off + 2)?;
                Some(if le {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                })
            };
            let rd32 = |off: usize| -> Option<u32> {
                let b = tiff.get(off..off + 4)?;
                Some(if le {
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                })
            };
            let Some(ifd_off) = rd32(4).map(|v| v as usize) else {
                return out;
            };
            let Some(entries) = rd16(ifd_off).map(|v| v as usize) else {
                return out;
            };
            for i in 0..entries.min(64) {
                let eoff = ifd_off + 2 + i * 12;
                let (Some(tag), Some(typ), Some(cnt)) =
                    (rd16(eoff), rd16(eoff + 2), rd32(eoff + 4))
                else {
                    break;
                };
                let label = match tag {
                    0x010F => "Hersteller",
                    0x0110 => "Kamera",
                    0x0112 => "Ausrichtung",
                    0x0131 => "Software",
                    0x0132 => "Aufnahme",
                    _ => continue,
                };
                if typ == 2 && cnt > 0 {
                    // ASCII string
                    let slice = if cnt <= 4 {
                        tiff.get(eoff + 8..eoff + 8 + cnt as usize)
                    } else {
                        rd32(eoff + 8).and_then(|o| tiff.get(o as usize..o as usize + cnt as usize))
                    };
                    if let Some(raw_s) = slice {
                        let s = String::from_utf8_lossy(raw_s)
                            .trim_end_matches('\0')
                            .trim()
                            .to_string();
                        if !s.is_empty() {
                            out.push((label.to_string(), s));
                        }
                    }
                } else if typ == 3 && tag == 0x0112 {
                    if let Some(val) = rd16(eoff + 8) {
                        out.push((label.to_string(), format!("{val}")));
                    }
                }
            }
            break;
        }
        pos += 2 + seg_len;
    }
    out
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

/// Work list of the decode thread. The main thread replaces `pending` wholesale on every
/// navigation step, so requests for images the user already skipped past are dropped
/// instead of being decoded in FIFO order ahead of the image they actually landed on.
#[derive(Default)]
struct DecodeQueue {
    pending: VecDeque<PathBuf>,
    shutdown: bool,
}

type DecodeShared = Arc<(Mutex<DecodeQueue>, Condvar)>;

/// Background decoder + LRU cache so ← / → zapping is instant for prefetched neighbours.
pub struct ImagePrefetcher {
    queue: DecodeShared,
    res_rx: Receiver<(PathBuf, Result<Arc<DecodedImage>, String>)>,
    cache: HashMap<PathBuf, Arc<DecodedImage>>,
    lru: VecDeque<PathBuf>,
    /// Paths handed to the worker whose result has not been drained yet (queued, being
    /// decoded, or sitting in the result channel).
    in_flight: HashSet<PathBuf>,
    max_entries: usize,
    max_bytes: usize,
    cached_bytes: usize,
}

impl Drop for ImagePrefetcher {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.shutdown = true;
            q.pending.clear();
        }
        cvar.notify_all();
    }
}

impl ImagePrefetcher {
    /// `wake` is called after every finished decode so the event loop can sleep on its fd.
    pub fn spawn(max_entries: usize, wake: impl Fn() + Send + 'static) -> Self {
        let queue: DecodeShared = Arc::new((Mutex::new(DecodeQueue::default()), Condvar::new()));
        let (res_tx, res_rx) = mpsc::channel::<(PathBuf, Result<Arc<DecodedImage>, String>)>();

        let worker_queue = Arc::clone(&queue);
        let _ = thread::Builder::new()
            .name("vexel-img-decode".into())
            .spawn(move || loop {
                let path = {
                    let (lock, cvar) = &*worker_queue;
                    let Ok(mut q) = lock.lock() else { return };
                    loop {
                        if q.shutdown {
                            return;
                        }
                        if let Some(p) = q.pending.pop_front() {
                            break p;
                        }
                        q = match cvar.wait(q) {
                            Ok(q) => q,
                            Err(_) => return,
                        };
                    }
                };
                let res = decode_image_file(&path).map(Arc::new);
                if res_tx.send((path, res)).is_err() {
                    return;
                }
                wake();
            });

        Self {
            queue,
            res_rx,
            cache: HashMap::new(),
            lru: VecDeque::new(),
            in_flight: HashSet::new(),
            max_entries: max_entries.max(3),
            max_bytes: 256 * 1024 * 1024,
            cached_bytes: 0,
        }
    }

    /// Replaces the decode queue: `current` (the image on screen) first, then `prefetch`
    /// in priority order. Anything queued earlier that is not in the new list is dropped;
    /// a decode already running is finished (and cached) but not restarted.
    pub fn schedule(&mut self, current: Option<&Path>, prefetch: &[PathBuf]) {
        let (lock, cvar) = &*self.queue;
        let Ok(mut q) = lock.lock() else { return };
        for stale in q.pending.drain(..) {
            self.in_flight.remove(&stale);
        }
        for p in current
            .into_iter()
            .chain(prefetch.iter().map(PathBuf::as_path))
        {
            if self.cache.contains_key(p) || self.in_flight.contains(p) {
                continue;
            }
            self.in_flight.insert(p.to_path_buf());
            q.pending.push_back(p.to_path_buf());
        }
        let has_work = !q.pending.is_empty();
        drop(q);
        if has_work {
            cvar.notify_one();
        }
    }

    pub fn get_cached(&mut self, path: &Path) -> Option<Arc<DecodedImage>> {
        let img = self.cache.get(path)?.clone();
        self.lru.retain(|p| p != path);
        self.lru.push_back(path.to_path_buf());
        Some(img)
    }

    pub fn invalidate(&mut self, path: &Path) {
        if let Some(old) = self.cache.remove(path) {
            self.cached_bytes = self.cached_bytes.saturating_sub(old.rgba.len());
        }
        self.lru.retain(|p| p != path);
    }

    pub fn update_cached(&mut self, img: Arc<DecodedImage>) {
        let path = img.path.clone();
        self.insert(path, img);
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
        if let Some(prev) = self.cache.remove(&path) {
            self.cached_bytes = self.cached_bytes.saturating_sub(prev.rgba.len());
        }
        self.lru.retain(|p| p != &path);
        self.cached_bytes = self.cached_bytes.saturating_add(img.rgba.len());
        self.lru.push_back(path.clone());
        self.cache.insert(path, img);
        while self.lru.len() > 1
            && (self.lru.len() > self.max_entries || self.cached_bytes > self.max_bytes)
        {
            if let Some(oldest) = self.lru.pop_front() {
                if let Some(evicted) = self.cache.remove(&oldest) {
                    self.cached_bytes = self.cached_bytes.saturating_sub(evicted.rgba.len());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetcher_replaces_stale_requests_and_wakes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wakes);
        let mut pf = ImagePrefetcher::spawn(4, move || {
            w.fetch_add(1, Ordering::SeqCst);
        });
        let missing = |n: &str| PathBuf::from(format!("/nonexistent/vexel-{n}.png"));
        pf.schedule(Some(&missing("a")), &[missing("b"), missing("c")]);
        // Jump elsewhere: requests not started yet are dropped, the new one queued.
        pf.schedule(Some(&missing("d")), &[]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut seen = Vec::new();
        while !seen.contains(&missing("d")) && std::time::Instant::now() < deadline {
            seen.extend(pf.drain_ready().into_iter().map(|(p, r)| {
                assert!(r.is_err());
                p
            }));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(seen.contains(&missing("d")));
        assert!(wakes.load(Ordering::SeqCst) >= 1);
        // Nothing left in flight: dropped requests were forgotten, not leaked.
        std::thread::sleep(std::time::Duration::from_millis(50));
        pf.drain_ready();
        assert!(pf.in_flight.is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vexel-view-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn folder_scan_always_lands_on_the_requested_file() {
        let dir = temp_dir("scan");
        for name in ["b.png", "A.JPG", "c.webp", "notes.txt", "scan"] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        fs::create_dir(dir.join("sub.png")).unwrap();
        let names = |list: &[PathBuf]| -> Vec<String> {
            list.iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };

        // A folder: its images in case-insensitive name order, directories left out.
        let (list, idx) = scan_folder_images(&dir);
        assert_eq!(names(&list), ["A.JPG", "b.png", "c.webp"]);
        assert_eq!(idx, 0);

        let (list, idx) = scan_folder_images(&dir.join("c.webp"));
        assert_eq!(names(&list), ["A.JPG", "b.png", "c.webp"]);
        assert_eq!(idx, 2);

        // No image extension: the requested file is shown, not the first image of the folder.
        let (list, idx) = scan_folder_images(&dir.join("scan"));
        assert_eq!(names(&list), ["A.JPG", "b.png", "c.webp", "scan"]);
        assert_eq!(list[idx], dir.join("scan"));

        // A file that does not exist gets its place too, so the error names the right file.
        let (list, idx) = scan_folder_images(&dir.join("bb.png"));
        assert_eq!(names(&list), ["A.JPG", "b.png", "bb.png", "c.webp"]);
        assert_eq!(idx, 2);

        let (list, idx) = scan_folder_images(Path::new("/nonexistent/vexel-view/x.png"));
        assert_eq!(list, [PathBuf::from("/nonexistent/vexel-view/x.png")]);
        assert_eq!(idx, 0);
        let _ = fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn crops_rgba_image_and_parses_jpeg_exif() {
        // 4x2 image where pixel (x, y) has R=x*50, G=y*100
        let mut rgba = Vec::new();
        for y in 0..2u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x * 50, y * 100, 12, 255]);
            }
        }
        let mut img = DecodedImage {
            path: PathBuf::from("a.png"),
            width: 4,
            height: 2,
            file_size: 32,
            format_label: "PNG".into(),
            rgba,
        };
        assert!(img.crop(1, 0, 2, 2));
        assert_eq!((img.width, img.height), (2, 2));
        // Top-left cropped pixel was (1, 0) -> R=50, G=0
        assert_eq!(&img.rgba[0..4], &[50, 0, 12, 255]);
        // Bottom-right cropped pixel was (2, 1) -> R=100, G=100
        assert_eq!(&img.rgba[12..16], &[100, 100, 12, 255]);

        // Minimal synthetic JPEG with APP1 Exif II header + Make="VEXEL"
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II"); // little-endian
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset = 8
        tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
                                                     // Tag 0x010F (Make), type 2 (ASCII), count 6 ("VEXEL\0"), value offset = 26
        tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&6u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        tiff.extend_from_slice(b"VEXEL\0");

        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        let seg_len = (2 + 6 + tiff.len()) as u16;
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);

        let tags = parse_basic_exif_bytes(&jpeg);
        assert_eq!(tags, vec![("Hersteller".to_string(), "VEXEL".to_string())]);
    }
}
