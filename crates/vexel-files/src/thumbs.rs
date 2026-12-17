use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use image::imageops::FilterType;
use image::ImageReader;
use vexel_ui::icons::decode_svg_bytes;

/// Max dimension (px) for Icon Grid thumbnails (covers zoomed 2x HiDPI tiles cleanly).
pub const THUMB_LARGE_PX: u32 = 240;
/// Max dimension (px) for List View thumbnails (covers 32x22 logical at 2x HiDPI).
pub const THUMB_SMALL_PX: u32 = 64;

const MAX_LOCAL_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_REMOTE_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SVG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;

#[derive(Debug, Clone)]
pub struct ThumbBitmap {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA8888 pixels.
    pub rgba: Vec<u8>,
}

/// Dual-resolution pre-scaled thumbnail so both List View (48px) and Icon View (160px)
/// blit with zero per-frame heavy downsampling.
#[derive(Debug, Clone)]
pub struct ThumbEntry {
    pub large: ThumbBitmap,
    pub small: ThumbBitmap,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub size: u64,
    pub modified_secs: i64,
}

#[derive(Debug, Clone)]
enum CacheSlot {
    Ready(Arc<ThumbEntry>),
    Failed,
}

enum DecodeOutcome {
    Ready(Arc<ThumbEntry>),
    Failed,
    Cancelled,
}

struct ThumbJob {
    key: ThumbKey,
    generation: u64,
    is_remote: bool,
}

struct SharedQueue {
    stack: Vec<ThumbJob>,
    queued_keys: HashSet<ThumbKey>,
    shutdown: bool,
}

/// Returns true if the file extension is supported by the async thumbnail engine.
pub fn is_thumbnailable_name(name: &str) -> bool {
    let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "svg"
    )
}

/// Whether a thumbnail can be made: images we decode ourselves, plus any type an
/// installed freedesktop thumbnailer handles.
pub fn can_thumbnail(name: &str) -> bool {
    is_thumbnailable_name(name) || crate::xdg_thumbs::has_thumbnailer_for_name(name)
}

fn entry_from_rgba(img: image::RgbaImage) -> ThumbEntry {
    let large = crate::xdg_thumbs::fit(img, THUMB_LARGE_PX);
    let small = crate::xdg_thumbs::fit(large.clone(), THUMB_SMALL_PX);
    let (lw, lh) = large.dimensions();
    let (sw, sh) = small.dimensions();
    ThumbEntry {
        large: ThumbBitmap {
            width: lw,
            height: lh,
            rgba: large.into_raw(),
        },
        small: ThumbBitmap {
            width: sw,
            height: sh,
            rgba: small.into_raw(),
        },
    }
}

pub fn decode_thumbnail(path: &Path, size: u64, is_remote: bool) -> Option<ThumbEntry> {
    use crate::xdg_thumbs::{external_thumbnail, Flavor, Slot};
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let meta = fs::metadata(path).ok();
    // A FIFO named like an image would block the worker forever.
    if !meta.as_ref().is_some_and(|m| m.is_file()) {
        return None;
    }
    if !is_thumbnailable_name(&name) {
        // External thumbnailers are too slow over the network.
        if is_remote {
            return None;
        }
        return external_thumbnail(path, meta.as_ref()?, THUMB_LARGE_PX).map(entry_from_rgba);
    }
    // Network mounts keep their own size caps and do not touch the shared cache.
    let slot = meta
        .as_ref()
        .filter(|_| !is_remote)
        .and_then(|m| Slot::new(path, m));
    if let Some(img) = slot.as_ref().and_then(|s| s.lookup(Flavor::Large)) {
        return Some(entry_from_rgba(img));
    }
    decode_own(path, size, is_remote, slot.as_ref())
}

fn decode_own(
    path: &Path,
    size: u64,
    is_remote: bool,
    slot: Option<&crate::xdg_thumbs::Slot>,
) -> Option<ThumbEntry> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let max_bytes = if ext == "svg" {
        MAX_SVG_BYTES
    } else if is_remote {
        MAX_REMOTE_IMAGE_BYTES
    } else {
        MAX_LOCAL_IMAGE_BYTES
    };
    if size == 0 || size > max_bytes {
        return None;
    }

    if ext == "svg" {
        let bytes = fs::read(path).ok()?;
        if bytes.len() as u64 > MAX_SVG_BYTES {
            return None;
        }
        let large_pix = decode_svg_bytes(&bytes, THUMB_LARGE_PX, None)?;
        let small_pix =
            decode_svg_bytes(&bytes, THUMB_SMALL_PX, None).unwrap_or_else(|| large_pix.clone());
        return Some(ThumbEntry {
            large: ThumbBitmap {
                width: large_pix.width,
                height: large_pix.height,
                rgba: large_pix.rgba,
            },
            small: ThumbBitmap {
                width: small_pix.width,
                height: small_pix.height,
                rgba: small_pix.rgba,
            },
        });
    }

    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0
        || h == 0
        || w > MAX_IMAGE_DIM
        || h > MAX_IMAGE_DIM
        || (w as u64) * (h as u64) > MAX_IMAGE_PIXELS
    {
        return None;
    }

    let decode_reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let img = decode_oriented(decode_reader, limits)?;

    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w == 0 || orig_h == 0 {
        return None;
    }

    // Share the result with other apps through ~/.cache/thumbnails/large.
    let img = if let Some(slot) = slot {
        let px = crate::xdg_thumbs::Flavor::Large.px();
        let shared = if orig_w > px || orig_h > px {
            img.resize(px, px, FilterType::Triangle)
        } else {
            img
        };
        slot.store(crate::xdg_thumbs::Flavor::Large, &shared.to_rgba8());
        shared
    } else {
        img
    };
    let (orig_w, orig_h) = (img.width(), img.height());

    // Triangle filter is dramatically faster than Lanczos3 while looking crisp at thumbnail sizes.
    let large_img = if orig_w > THUMB_LARGE_PX || orig_h > THUMB_LARGE_PX {
        img.resize(THUMB_LARGE_PX, THUMB_LARGE_PX, FilterType::Triangle)
    } else {
        img
    };
    let small_img = if large_img.width() > THUMB_SMALL_PX || large_img.height() > THUMB_SMALL_PX {
        large_img.resize(THUMB_SMALL_PX, THUMB_SMALL_PX, FilterType::Triangle)
    } else {
        large_img.clone()
    };

    let large_rgba = large_img.to_rgba8();
    let (lw, lh) = large_rgba.dimensions();
    let small_rgba = small_img.to_rgba8();
    let (sw, sh) = small_rgba.dimensions();

    Some(ThumbEntry {
        large: ThumbBitmap {
            width: lw,
            height: lh,
            rgba: large_rgba.into_raw(),
        },
        small: ThumbBitmap {
            width: sw,
            height: sh,
            rgba: small_rgba.into_raw(),
        },
    })
}

/// Decodes and applies the EXIF orientation (phone photos are stored sideways with
/// a rotate tag; the shared thumbnail cache must hold them upright, like other apps).
fn decode_oriented<R: std::io::BufRead + std::io::Seek>(
    mut reader: ImageReader<R>,
    limits: image::Limits,
) -> Option<image::DynamicImage> {
    use image::ImageDecoder;
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    // ImageReader::decode checks the buffer size against max_alloc before
    // allocating; from_decoder does not, so do it here.
    let mut budget = limits;
    budget.reserve(decoder.total_bytes()).ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Some(img)
}

/// Decodes an image scaled to fit `max_px` (for the preview), with the same
/// size limits as thumbnails.
pub fn decode_image_max(path: &Path, max_px: u32) -> Option<ThumbBitmap> {
    let size = fs::metadata(path).ok()?.len();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" {
        if size > MAX_SVG_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let pix = decode_svg_bytes(&bytes, max_px, None)?;
        return Some(ThumbBitmap {
            width: pix.width,
            height: pix.height,
            rgba: pix.rgba,
        });
    }
    if size == 0 || size > MAX_LOCAL_IMAGE_BYTES {
        return None;
    }
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(256 * 1024 * 1024);
    let img = decode_oriented(reader, limits)?;
    if (img.width() as u64) * (img.height() as u64) > MAX_IMAGE_PIXELS {
        return None;
    }
    let img = if img.width() > max_px || img.height() > max_px {
        img.resize(max_px, max_px, FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(ThumbBitmap {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// Multi-threaded background thumbnail generator with LIFO scheduling, directory generation
/// cancellation, negative failure caching, and bounded LRU memory cap.
pub struct ThumbnailCache {
    queue: Arc<(Mutex<SharedQueue>, Condvar)>,
    res_rx: Receiver<(ThumbKey, DecodeOutcome)>,
    generation: Arc<AtomicU64>,
    /// Slot + last-use tick. `get` refreshes the tick, so thumbnails that are on screen are
    /// never evicted in favour of ones that scrolled away (true LRU instead of FIFO).
    cache: HashMap<ThumbKey, (CacheSlot, Cell<u64>)>,
    use_tick: Cell<u64>,
    in_flight: HashSet<ThumbKey>,
    max_entries: usize,
}

impl ThumbnailCache {
    pub fn spawn(max_entries: usize, worker_threads: usize) -> Self {
        let queue = Arc::new((
            Mutex::new(SharedQueue {
                stack: Vec::with_capacity(64),
                queued_keys: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let generation = Arc::new(AtomicU64::new(1));
        let (res_tx, res_rx) = mpsc::channel::<(ThumbKey, DecodeOutcome)>();

        let workers = worker_threads.clamp(1, 4);
        for i in 0..workers {
            let q = Arc::clone(&queue);
            let gen = Arc::clone(&generation);
            let tx = res_tx.clone();
            let _ = thread::Builder::new()
                .name(format!("vexel-thumb-{i}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut guard = match lock.lock() {
                                Ok(g) => g,
                                Err(_) => break,
                            };
                            while guard.stack.is_empty() && !guard.shutdown {
                                guard = match cv.wait(guard) {
                                    Ok(g) => g,
                                    Err(_) => return,
                                };
                            }
                            if guard.shutdown {
                                break;
                            }
                            let job = guard.stack.pop();
                            if let Some(ref j) = job {
                                guard.queued_keys.remove(&j.key);
                            }
                            job
                        };

                        let Some(job) = job else {
                            continue;
                        };
                        // Skip stale jobs from previous directories immediately.
                        if job.generation != gen.load(Ordering::Relaxed) {
                            let _ = tx.send((job.key, DecodeOutcome::Cancelled));
                            crate::waker::wake();
                            continue;
                        }
                        // A panicking decoder counts as a failed thumbnail; the worker
                        // lives on and the key leaves `in_flight`.
                        let decoded = crate::guard::catch("thumbnail", || {
                            decode_thumbnail(&job.key.path, job.key.size, job.is_remote)
                        });
                        let outcome = match decoded.flatten() {
                            Some(entry) => DecodeOutcome::Ready(Arc::new(entry)),
                            None => DecodeOutcome::Failed,
                        };
                        if tx.send((job.key, outcome)).is_err() {
                            break;
                        }
                        crate::waker::wake();
                    }
                });
        }

        Self {
            queue,
            res_rx,
            generation,
            cache: HashMap::new(),
            use_tick: Cell::new(0),
            in_flight: HashSet::new(),
            max_entries: max_entries.max(32),
        }
    }

    /// Cancels queued (not-yet-started) thumbnail jobs when switching directories.
    pub fn bump_generation(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        let (lock, _) = &*self.queue;
        if let Ok(mut guard) = lock.lock() {
            for job in guard.stack.drain(..) {
                self.in_flight.remove(&job.key);
            }
            guard.queued_keys.clear();
        }
    }

    /// Look up an already-decoded thumbnail without blocking.
    pub fn get(&self, key: &ThumbKey) -> Option<&Arc<ThumbEntry>> {
        match self.cache.get(key) {
            Some((CacheSlot::Ready(entry), last_used)) => {
                last_used.set(self.next_tick());
                Some(entry)
            }
            _ => None,
        }
    }

    /// Request a thumbnail asynchronously if not cached or already in-flight.
    pub fn request(&mut self, key: ThumbKey, is_remote: bool) {
        if self.cache.contains_key(&key) || self.in_flight.contains(&key) {
            return;
        }
        let gen = self.generation.load(Ordering::Relaxed);
        let (lock, cv) = &*self.queue;
        if let Ok(mut guard) = lock.lock() {
            if guard.queued_keys.contains(&key) {
                return;
            }
            // Keep pending stack bounded so rapid scrolling only decodes recent viewport items.
            if guard.stack.len() >= 96 {
                let drop_count = guard.stack.len() - 64;
                let dropped: Vec<ThumbJob> = guard.stack.drain(0..drop_count).collect();
                for job in dropped {
                    guard.queued_keys.remove(&job.key);
                    self.in_flight.remove(&job.key);
                }
            }
            guard.queued_keys.insert(key.clone());
            guard.stack.push(ThumbJob {
                key: key.clone(),
                generation: gen,
                is_remote,
            });
            self.in_flight.insert(key);
            cv.notify_one();
        }
    }

    /// Drains finished background decodes. Returns true if at least one new thumbnail arrived.
    pub fn drain_ready(&mut self) -> bool {
        let mut updated = false;
        while let Ok((key, outcome)) = self.res_rx.try_recv() {
            self.in_flight.remove(&key);
            match outcome {
                DecodeOutcome::Ready(entry) => {
                    self.insert(key, CacheSlot::Ready(entry));
                    updated = true;
                }
                DecodeOutcome::Failed => {
                    self.insert(key, CacheSlot::Failed);
                }
                DecodeOutcome::Cancelled => {}
            }
        }
        updated
    }

    pub fn has_in_flight(&self) -> bool {
        !self.in_flight.is_empty()
    }

    pub fn clear(&mut self) {
        self.bump_generation();
        self.cache.clear();
        self.in_flight.clear();
    }

    fn next_tick(&self) -> u64 {
        let t = self.use_tick.get().wrapping_add(1);
        self.use_tick.set(t);
        t
    }

    fn insert(&mut self, key: ThumbKey, slot: CacheSlot) {
        let tick = self.next_tick();
        self.cache.insert(key, (slot, Cell::new(tick)));
        while self.cache.len() > self.max_entries {
            // O(n) over a few hundred entries, only when the cache is full.
            let Some(oldest) = self
                .cache
                .iter()
                .min_by_key(|(_, (_, used))| used.get())
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.cache.remove(&oldest);
        }
    }
}

impl Drop for ThumbnailCache {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            guard.stack.clear();
            cv.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_orientation_is_applied() {
        use image::ImageEncoder;
        let dir = std::env::temp_dir().join(format!("vexel-exif-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("sideways.png");
        let img = image::RgbaImage::from_pixel(40, 20, image::Rgba([200, 10, 10, 255]));
        let mut enc = image::codecs::png::PngEncoder::new(fs::File::create(&p).unwrap());
        // TIFF header + one IFD entry: Orientation (0x0112) = 6 (rotate 90° CW).
        let exif = vec![
            0x49, 0x49, 0x2A, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0,
            0, 0,
        ];
        enc.set_exif_metadata(exif).unwrap();
        enc.write_image(img.as_raw(), 40, 20, image::ExtendedColorType::Rgba8)
            .unwrap();
        let shown = decode_image_max(&p, 512).unwrap();
        assert_eq!((shown.width, shown.height), (20, 40));
        let _ = fs::remove_dir_all(&dir);
    }
    use image::{ImageBuffer, Rgba};
    use std::time::{Duration, Instant};

    #[test]
    fn decodes_png_and_svg_thumbnails_in_dual_sizes() {
        let tmp = std::env::temp_dir().join(format!("vexel-thumb-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);

        // Create a 320x160 PNG
        let png_path = tmp.join("sample.png");
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(320, 160, Rgba([40, 120, 220, 255]));
        img.save(&png_path).expect("save png");
        let png_size = fs::metadata(&png_path).unwrap().len();

        let entry = decode_thumbnail(&png_path, png_size, false).expect("decode png thumb");
        assert_eq!((entry.large.width, entry.large.height), (240, 120));
        assert_eq!((entry.small.width, entry.small.height), (64, 32));

        // Create an SVG
        let svg_path = tmp.join("icon.svg");
        fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><circle cx="32" cy="32" r="24" fill="#3fcf8e"/></svg>"##,
        )
        .unwrap();
        let svg_size = fs::metadata(&svg_path).unwrap().len();
        let svg_entry = decode_thumbnail(&svg_path, svg_size, false).expect("decode svg thumb");
        assert_eq!(svg_entry.large.width, THUMB_LARGE_PX);
        assert_eq!(svg_entry.small.width, THUMB_SMALL_PX);

        // Remote size cap enforcement
        assert!(decode_thumbnail(&png_path, MAX_REMOTE_IMAGE_BYTES + 1, true).is_none());

        // Async cache test
        let mut cache = ThumbnailCache::spawn(32, 1);
        let key = ThumbKey {
            path: png_path.clone(),
            size: png_size,
            modified_secs: 1,
        };
        cache.request(key.clone(), false);
        let deadline = Instant::now() + Duration::from_secs(3);
        while cache.get(&key).is_none() && Instant::now() < deadline {
            cache.drain_ready();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(cache.get(&key).is_some());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detects_thumbnailable_extensions() {
        assert!(is_thumbnailable_name("photo.JPG"));
        assert!(is_thumbnailable_name("logo.svg"));
        assert!(is_thumbnailable_name("banner.webp"));
        assert!(!is_thumbnailable_name("main.rs"));
        assert!(!is_thumbnailable_name("archive.tar.gz"));
    }
}
