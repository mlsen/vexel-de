use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufReader};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::SystemTime;

use image::{DynamicImage, ImageDecoder, ImageFormat};

/// What is known about the file besides its pixels; carried over when the image is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// By content, not by file name.
    pub format: ImageFormat,
    pub exif: Option<Vec<u8>>,
    pub icc: Option<Vec<u8>>,
}

/// Tells whether another program has changed a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    device: u64,
    inode: u64,
    changed: (i64, i64),
    modified: Option<SystemTime>,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self::from_meta(&meta))
    }

    pub fn from_meta(meta: &fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            device: meta.dev(),
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            modified: meta.modified().ok(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    /// The file these pixels (before any edit) were read from or written to.
    pub file: FileStamp,
    pub format_label: String,
    pub source: Arc<SourceInfo>,
    pub rgba: Arc<Vec<u8>>,
}

impl DecodedImage {
    pub fn from_dynamic(
        path: PathBuf,
        file: FileStamp,
        format_label: String,
        source: SourceInfo,
        img: DynamicImage,
    ) -> Self {
        // `into_rgba8` reuses the buffer for RGBA sources and frees the source early otherwise.
        let rgba_img = img.into_rgba8();
        let (width, height) = rgba_img.dimensions();
        Self {
            path,
            width,
            height,
            file,
            format_label,
            source: Arc::new(source),
            rgba: Arc::new(rgba_img.into_raw()),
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
        self.rgba = Arc::new(out);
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
        self.rgba = Arc::new(out);
    }

    /// Horizontal mirror (left <-> right)
    pub fn flip_horizontal(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        let rgba = Arc::make_mut(&mut self.rgba);
        for y in 0..h {
            let row = y * w;
            for x in 0..(w / 2) {
                let a = (row + x) * 4;
                let b = (row + (w - 1 - x)) * 4;
                for c in 0..4 {
                    rgba.swap(a + c, b + c);
                }
            }
        }
    }

    /// Vertical mirror (top <-> bottom)
    pub fn flip_vertical(&mut self) {
        let (w, h) = (self.width as usize, self.height as usize);
        let row_bytes = w * 4;
        let rgba = Arc::make_mut(&mut self.rgba);
        for y in 0..(h / 2) {
            let top = y * row_bytes;
            let bot = (h - 1 - y) * row_bytes;
            for i in 0..row_bytes {
                rgba.swap(top + i, bot + i);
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
        self.rgba = Arc::new(out);
        true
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

/// A named pipe can be opened explicitly or replace a file after a folder scan.
/// It must not leave the only decoder or saver waiting for a writer.
pub fn open_image_file(path: &Path) -> io::Result<fs::File> {
    let source = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !source.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(source)
}

#[cfg(test)]
pub fn decode_image_file(path: &Path) -> Result<DecodedImage, String> {
    decode_if(path, |_| true).transpose().unwrap()
}

/// Check the prefetch budget after reading the header and reuse the decoder for the pixels.
/// In particular, even a dimensions-only JPEG decoder reads the entire file into memory.
fn decode_if(
    path: &Path,
    accept: impl FnOnce(usize) -> bool,
) -> Result<Option<DecodedImage>, String> {
    let err =
        |key: &str, e: &dyn std::fmt::Display| vexel_i18n::tf(key, &[("error", &e.to_string())]);
    let source = open_image_file(path).map_err(|e| err("view.err_read", &e))?;
    let file = FileStamp::from_meta(&source.metadata().map_err(|e| err("view.err_read", &e))?);
    let fmt_lbl = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "IMG".into());
    const MAX_VIEW_DIM: u32 = 32_768;
    const MAX_VIEW_PIXELS: u64 = 200_000_000;
    const MAX_DECODED_BYTES: u64 = 1024 * 1024 * 1024;
    let mut reader = image::ImageReader::new(BufReader::new(source));
    if let Ok(format) = ImageFormat::from_path(path) {
        reader.set_format(format);
    }
    let mut reader = reader
        .with_guessed_format()
        .map_err(|e| err("view.err_format", &e))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_VIEW_DIM);
    limits.max_image_height = Some(MAX_VIEW_DIM);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    let format = reader.format();
    if format == Some(ImageFormat::Jpeg) && file.len > MAX_DECODED_BYTES {
        return Err(err(
            "view.err_read",
            &io::Error::from(io::ErrorKind::FileTooLarge),
        ));
    }
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| err("view.err_dimensions", &e))?;
    let (w, h) = decoder.dimensions();
    let too_large = || {
        let (w, h) = (w.to_string(), h.to_string());
        vexel_i18n::tf("view.err_too_large", &[("w", &w), ("h", &h)])
    };
    if w == 0
        || h == 0
        || w > MAX_VIEW_DIM
        || h > MAX_VIEW_DIM
        || (w as u64) * (h as u64) > MAX_VIEW_PIXELS
    {
        return Err(too_large());
    }
    if decoder.total_bytes() > MAX_DECODED_BYTES {
        return Err(too_large());
    }
    if !accept(w as usize * h as usize * 4) {
        return Ok(None);
    }
    let source = SourceInfo {
        format: format.unwrap_or(ImageFormat::Png),
        exif: decoder.exif_metadata().ok().flatten(),
        icc: decoder.icc_profile().ok().flatten(),
    };
    let orientation = decoder.orientation().map(|o| o.to_exif()).unwrap_or(1);
    let img = DynamicImage::from_decoder(decoder).map_err(|e| err("view.err_decode", &e))?;
    let mut decoded = DecodedImage::from_dynamic(path.to_path_buf(), file, fmt_lbl, source, img);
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
    Ok(Some(decoded))
}

/// The EXIF facts the info card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExifTag {
    Make,
    Model,
    Orientation,
    Software,
    DateTime,
}

impl ExifTag {
    fn from_id(id: u16) -> Option<Self> {
        Some(match id {
            0x010F => Self::Make,
            0x0110 => Self::Model,
            0x0112 => Self::Orientation,
            0x0131 => Self::Software,
            0x0132 => Self::DateTime,
            _ => return None,
        })
    }

    pub fn label(self) -> String {
        vexel_i18n::t(match self {
            Self::Make => "view.exif_make",
            Self::Model => "view.exif_model",
            Self::Orientation => "view.exif_orientation",
            Self::Software => "view.exif_software",
            Self::DateTime => "view.exif_date",
        })
    }
}

/// Read the cached EXIF block, so displaying a prefetched image needs no file I/O.
pub fn parse_basic_exif(data: &[u8]) -> Vec<(ExifTag, String)> {
    let mut out = Vec::new();
    let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
    if tiff.len() < 8 {
        return out;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return out,
    };
    let rd16 = |off: usize| -> Option<u16> {
        let b = tiff.get(off..)?.get(..2)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let rd32 = |off: usize| -> Option<u32> {
        let b = tiff.get(off..)?.get(..4)?;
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
        let (Some(tag), Some(typ), Some(cnt)) = (rd16(eoff), rd16(eoff + 2), rd32(eoff + 4)) else {
            break;
        };
        let Some(tag) = ExifTag::from_id(tag) else {
            continue;
        };
        if typ == 2 && (1..=4096).contains(&cnt) {
            // ASCII string
            let slice = if cnt <= 4 {
                tiff.get(eoff + 8..eoff + 8 + cnt as usize)
            } else {
                rd32(eoff + 8).and_then(|o| tiff.get(o as usize..)?.get(..cnt as usize))
            };
            if let Some(raw_s) = slice {
                let s = String::from_utf8_lossy(raw_s)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string();
                if !s.is_empty() {
                    out.push((tag, s));
                }
            }
        } else if typ == 3 && tag == ExifTag::Orientation {
            if let Some(val) = rd16(eoff + 8) {
                out.push((tag, val.to_string()));
            }
        }
    }
    out
}

/// Work list of the decode thread. The main thread replaces `pending` wholesale on every
/// navigation step, so requests for images the user already skipped past are dropped
/// instead of being decoded in FIFO order ahead of the image they actually landed on.
#[derive(Default)]
struct DecodeQueue {
    pending: VecDeque<PathBuf>,
    /// Images worth keeping, the one on screen first, then by how soon they are likely to
    /// be shown; with the size of their pixels once known.
    wanted: Vec<(PathBuf, Option<usize>)>,
    /// Paths handed to the worker whose result has not been drained yet (queued, being
    /// decoded, or sitting in the result channel).
    in_flight: HashSet<PathBuf>,
    shutdown: bool,
}

impl DecodeQueue {
    /// Notes the size of `path`. `false` if it does not fit into `max_bytes` next to the
    /// images that matter more: it would be thrown out of the cache right away.
    fn fits(&mut self, path: &Path, bytes: usize, max_bytes: usize) -> bool {
        let Some(rank) = self.wanted.iter().position(|(p, _)| p == path) else {
            return false;
        };
        let ahead: usize = self.wanted[..rank].iter().filter_map(|(_, b)| *b).sum();
        self.wanted[rank].1 = Some(bytes);
        rank == 0 || ahead.saturating_add(bytes) <= max_bytes
    }
}

type DecodeShared = Arc<(Mutex<DecodeQueue>, Condvar)>;

/// Pixels kept in memory for images that are not on screen (a 24 MP photo takes 96 MB).
const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// Background decoder + cache so ← / → zapping is instant for prefetched neighbours.
pub struct ImagePrefetcher {
    queue: DecodeShared,
    res_rx: Receiver<(PathBuf, Result<Arc<DecodedImage>, String>)>,
    cache: HashMap<PathBuf, Arc<DecodedImage>>,
    lru: VecDeque<PathBuf>,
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
        Self::with_budget(max_entries, MAX_CACHE_BYTES, wake)
    }

    fn with_budget(max_entries: usize, max_bytes: usize, wake: impl Fn() + Send + 'static) -> Self {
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
                let result = decode_if(&path, |bytes| {
                    let Ok(mut q) = worker_queue.0.lock() else {
                        return false;
                    };
                    let fits = q.fits(&path, bytes, max_bytes);
                    if !fits {
                        q.in_flight.remove(&path);
                    }
                    fits
                });
                let Some(res) = result.transpose() else {
                    continue;
                };
                let res = res.map(Arc::new);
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
            max_entries: max_entries.max(3),
            max_bytes,
            cached_bytes: 0,
        }
    }

    /// Replaces the decode queue: `current` (the image on screen) first, then `prefetch`
    /// in priority order, as far as they are not cached yet and fit into the cache together.
    /// Anything queued earlier that is not in the new list is dropped; a decode already
    /// running is finished (and cached) but not restarted.
    pub fn schedule(&mut self, current: &Path, prefetch: &[PathBuf]) {
        let (lock, cvar) = &*self.queue;
        let Ok(mut guard) = lock.lock() else { return };
        let q = &mut *guard;
        for stale in q.pending.drain(..) {
            q.in_flight.remove(&stale);
        }
        let known = std::mem::take(&mut q.wanted);
        for p in std::iter::once(current).chain(prefetch.iter().map(PathBuf::as_path)) {
            let cached = self.cache.get(p).map(|img| img.rgba.len());
            // One still being decoded has its size from the previous list.
            let bytes = cached.or_else(|| known.iter().find(|(k, _)| k == p)?.1);
            q.wanted.push((p.to_path_buf(), bytes));
            if cached.is_none() && q.in_flight.insert(p.to_path_buf()) {
                q.pending.push_back(p.to_path_buf());
            }
        }
        let has_work = !q.pending.is_empty();
        drop(guard);
        if has_work {
            cvar.notify_one();
        }
    }

    /// The decoded image, unless the file has changed since.
    pub fn get_cached(&mut self, path: &Path) -> Option<Arc<DecodedImage>> {
        let img = self.cache.get(path)?.clone();
        if FileStamp::of(path) != Some(img.file) {
            self.invalidate(path);
            return None;
        }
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
            if let Ok(mut q) = self.queue.0.lock() {
                q.in_flight.remove(&path);
            }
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
            let Some(victim) = self.least_useful() else {
                break;
            };
            self.invalidate(&victim);
        }
    }

    /// The image to give up first: the longest unused one that is not near the current
    /// position, else the one farthest from it.
    fn least_useful(&self) -> Option<PathBuf> {
        let q = self.queue.0.lock().ok()?;
        self.lru
            .iter()
            .find(|p| !q.wanted.iter().any(|(w, _)| w == *p))
            .or_else(|| {
                let mut wanted = q.wanted.iter().rev().map(|(w, _)| w);
                wanted.find(|w| self.cache.contains_key(*w))
            })
            .cloned()
    }
}

#[cfg(test)]
pub fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vexel-view-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// An image that was never on disk.
#[cfg(test)]
pub fn test_image(path: &str, width: u32, height: u32, rgba: Vec<u8>) -> DecodedImage {
    DecodedImage {
        path: PathBuf::from(path),
        width,
        height,
        file: FileStamp {
            len: rgba.len() as u64,
            ..FileStamp::default()
        },
        format_label: "PNG".into(),
        source: Arc::new(SourceInfo {
            format: ImageFormat::Png,
            exif: None,
            icc: None,
        }),
        rgba: Arc::new(rgba),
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
        pf.schedule(&missing("a"), &[missing("b"), missing("c")]);
        // Jump elsewhere: requests not started yet are dropped, the new one queued.
        pf.schedule(&missing("d"), &[]);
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
        assert!(pf.queue.0.lock().unwrap().in_flight.is_empty());
    }

    #[test]
    fn named_pipe_cannot_block_the_decoder() {
        use std::os::unix::ffi::OsStrExt;
        let dir = test_dir("decode-fifo");
        let path = dir.join("pipe.png");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = mpsc::channel();
        let mut pf = ImagePrefetcher::spawn(4, move || {
            let _ = tx.send(());
        });
        pf.schedule(&path, &[]);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(pf.drain_ready()[0].1.is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replacement_with_preserved_size_and_time_invalidates_the_cache() {
        let dir = test_dir("replaced");
        let path = dir.join("a.png");
        image::RgbaImage::new(3, 3).save(&path).unwrap();
        let mut pf = ImagePrefetcher::spawn(4, || {});
        pf.update_cached(Arc::new(decode_image_file(&path).unwrap()));
        let other = dir.join("b.png");
        fs::copy(&path, &other).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::File::open(&other)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        fs::rename(&other, &path).unwrap();
        assert!(pf.get_cached(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_changed_by_another_program_is_read_again() {
        let dir = test_dir("changed");
        let path = dir.join("a.png");
        image::RgbaImage::new(3, 3).save(&path).unwrap();
        let mut pf = ImagePrefetcher::spawn(4, || {});
        pf.update_cached(Arc::new(decode_image_file(&path).unwrap()));
        assert!(pf.get_cached(&path).is_some());
        image::RgbaImage::new(40, 3).save(&path).unwrap();
        assert!(pf.get_cached(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn next_image_is_ready_when_few_fit_into_the_cache() {
        let dir = test_dir("prefetch");
        let files: Vec<PathBuf> = (0..8).map(|i| dir.join(format!("{i}.png"))).collect();
        for f in &files {
            image::RgbaImage::new(10, 10).save(f).unwrap();
        }
        // Room for two of these images, like 24 MP photos in the real cache.
        let mut pf = ImagePrefetcher::with_budget(16, 1000, || {});
        let mut decoded = 0;
        for cur in 1..5usize {
            assert!(
                cur == 1 || pf.get_cached(&files[cur]).is_some(),
                "image {cur} was not prefetched"
            );
            let near: Vec<PathBuf> = [cur + 1, cur + 2, cur + 3, cur - 1]
                .map(|i| files[i].clone())
                .to_vec();
            pf.schedule(&files[cur], &near);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !pf.queue.0.lock().unwrap().in_flight.is_empty() {
                assert!(std::time::Instant::now() < deadline);
                decoded += pf.drain_ready().len();
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        // The first image, then one per step: nothing decoded in vain.
        assert_eq!(decoded, 5);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_scan_always_lands_on_the_requested_file() {
        let dir = test_dir("scan");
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
        let mut img = test_image("test.png", 2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]);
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
        let mut img = test_image("a.png", 4, 2, rgba);
        assert!(img.crop(1, 0, 2, 2));
        assert_eq!((img.width, img.height), (2, 2));
        // Top-left cropped pixel was (1, 0) -> R=50, G=0
        assert_eq!(&img.rgba[0..4], &[50, 0, 12, 255]);
        // Bottom-right cropped pixel was (2, 1) -> R=100, G=100
        assert_eq!(&img.rgba[12..16], &[100, 100, 12, 255]);

        // Little-endian JPEG EXIF block + Make="VEXEL"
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

        let tags = parse_basic_exif(&tiff);
        assert_eq!(tags, vec![(ExifTag::Make, "VEXEL".to_string())]);
    }
}
