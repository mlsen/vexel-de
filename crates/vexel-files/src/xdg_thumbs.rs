//! freedesktop thumbnails: the shared cache in `~/.cache/thumbnails` (so other apps
//! reuse ours and we reuse theirs) and the external `*.thumbnailer` programs for
//! types we cannot decode ourselves (videos, PDFs, fonts, …).
//!
//! Spec: <https://specifications.freedesktop.org/thumbnail-spec/latest/>

use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, Cursor};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use image::imageops::FilterType;
use image::RgbaImage;

/// Longest a thumbnailer may run before it is killed.
const THUMBNAILER_TIMEOUT: Duration = Duration::from_secs(12);
/// Largest input handed to an external thumbnailer.
const MAX_THUMBNAILER_BYTES: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Normal,
    Large,
    XLarge,
}

impl Flavor {
    pub fn px(self) -> u32 {
        match self {
            Flavor::Normal => 128,
            Flavor::Large => 256,
            Flavor::XLarge => 512,
        }
    }

    fn dir(self) -> &'static str {
        match self {
            Flavor::Normal => "normal",
            Flavor::Large => "large",
            Flavor::XLarge => "x-large",
        }
    }

    /// The smallest flavor at least `px` large.
    pub fn for_px(px: u32) -> Self {
        if px <= 128 {
            Flavor::Normal
        } else if px <= 256 {
            Flavor::Large
        } else {
            Flavor::XLarge
        }
    }
}

pub fn cache_root() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(
            std::env::temp_dir().join(format!("vexel-test-thumbs-{}", std::process::id())),
        );
    }
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|c| c.join("thumbnails"))
}

fn mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// File name of the thumbnail for `uri`: the MD5 of the URI in hex plus `.png`.
pub fn thumb_name(uri: &str) -> String {
    let d = md5(uri.as_bytes());
    let mut s = String::with_capacity(36);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s.push_str(".png");
    s
}

/// The spec forbids thumbnailing the thumbnail cache itself.
fn inside_cache(path: &Path) -> bool {
    cache_root().is_some_and(|r| path.starts_with(r))
}

/// Reads a cached thumbnail and returns it only if it still matches the file.
fn read_valid(thumb: &Path, uri: &str, mtime: u64) -> Option<RgbaImage> {
    let bytes = fs::read(thumb).ok()?;
    let reader = png::Decoder::new(Cursor::new(&bytes)).read_info().ok()?;
    let info = reader.info();
    let text = |key: &str| {
        info.uncompressed_latin1_text
            .iter()
            .find(|t| t.keyword == key)
            .map(|t| t.text.clone())
            .or_else(|| {
                info.utf8_text
                    .iter()
                    .find(|t| t.keyword == key)
                    .and_then(|t| t.get_text().ok())
            })
    };
    if text("Thumb::MTime")?.trim().parse::<u64>().ok()? != mtime {
        return None;
    }
    if let Some(u) = text("Thumb::URI") {
        if u != uri {
            return None;
        }
    }
    Some(image::load_from_memory(&bytes).ok()?.to_rgba8())
}

/// `dir` is a real directory (no symlink) of ours that nobody else can access.
fn owned_private_dir(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(dir)
        .is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0)
}

fn private_dir(dir: &Path) -> bool {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_ok()
}

/// Writes a thumbnail PNG atomically (temp file + rename, mode 0600).
fn write_png(dest: &Path, img: &RgbaImage, uri: &str, mtime: u64, size: u64) -> Option<()> {
    let dir = dest.parent()?;
    if !private_dir(dir) {
        return None;
    }
    let tmp = dir.join(format!(
        ".{}.vexel-{}.tmp",
        dest.file_name()?.to_string_lossy(),
        std::process::id()
    ));
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .ok()?;
    let result = (|| -> Result<(), png::EncodingError> {
        let mut enc = png::Encoder::new(BufWriter::new(file), img.width(), img.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.add_text_chunk("Thumb::URI".into(), uri.into())?;
        enc.add_text_chunk("Thumb::MTime".into(), mtime.to_string())?;
        enc.add_text_chunk("Thumb::Size".into(), size.to_string())?;
        enc.add_text_chunk("Software".into(), "VEXEL Files".into())?;
        let mut w = enc.write_header()?;
        w.write_image_data(img.as_raw())?;
        w.finish()
    })();
    if result.is_err() || fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    Some(())
}

fn fail_path(root: &Path, name: &str) -> PathBuf {
    root.join("fail").join("vexel-files").join(name)
}

/// A shared-cache entry for one file.
pub struct Slot {
    uri: String,
    name: String,
    root: PathBuf,
    mtime: u64,
    size: u64,
}

impl Slot {
    pub fn new(path: &Path, meta: &fs::Metadata) -> Option<Self> {
        if inside_cache(path) || !meta.is_file() {
            return None;
        }
        let uri = crate::mime::file_uri(path);
        Some(Self {
            name: thumb_name(&uri),
            uri,
            root: cache_root()?,
            mtime: mtime_secs(meta),
            size: meta.len(),
        })
    }

    /// A valid cached thumbnail of at least `flavor` (or a larger one).
    pub fn lookup(&self, flavor: Flavor) -> Option<RgbaImage> {
        let all = [Flavor::Normal, Flavor::Large, Flavor::XLarge];
        all.iter().filter(|f| f.px() >= flavor.px()).find_map(|f| {
            read_valid(
                &self.root.join(f.dir()).join(&self.name),
                &self.uri,
                self.mtime,
            )
        })
    }

    pub fn store(&self, flavor: Flavor, img: &RgbaImage) {
        let dest = self.root.join(flavor.dir()).join(&self.name);
        let _ = write_png(&dest, img, &self.uri, self.mtime, self.size);
    }

    /// Whether an earlier attempt failed for this version of the file.
    pub fn failed(&self) -> bool {
        read_valid(&fail_path(&self.root, &self.name), &self.uri, self.mtime).is_some()
    }

    pub fn mark_failed(&self) {
        let img = RgbaImage::new(1, 1);
        let _ = write_png(
            &fail_path(&self.root, &self.name),
            &img,
            &self.uri,
            self.mtime,
            self.size,
        );
    }
}

/// Scales down to fit `px` (keeping smaller images as they are).
pub fn fit(img: RgbaImage, px: u32) -> RgbaImage {
    if img.width() <= px && img.height() <= px {
        return img;
    }
    image::DynamicImage::ImageRgba8(img)
        .resize(px, px, FilterType::Triangle)
        .to_rgba8()
}

// ---------------------------------------------------------------------------
// External thumbnailers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Thumbnailer {
    pub exec: String,
    pub mimes: Vec<String>,
}

pub fn parse_thumbnailer(text: &str) -> Option<Thumbnailer> {
    let mut in_entry = false;
    let (mut exec, mut mimes, mut try_exec) = (None, Vec::new(), None);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Thumbnailer Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "Exec" => exec = Some(v.trim().to_string()),
            "TryExec" => try_exec = Some(v.trim().to_string()),
            "MimeType" => {
                mimes = v
                    .split(';')
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            _ => {}
        }
    }
    let exec = exec?;
    let program = try_exec.unwrap_or_else(|| exec.split_whitespace().next().unwrap_or("").into());
    crate::mime::find_program(&program)?;
    (!mimes.is_empty()).then_some(Thumbnailer { exec, mimes })
}

/// All installed thumbnailers by MIME type (user dirs first, first one wins).
fn thumbnailers() -> &'static HashMap<String, Thumbnailer> {
    static ALL: OnceLock<HashMap<String, Thumbnailer>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut map: HashMap<String, Thumbnailer> = HashMap::new();
        for dir in crate::mime::data_dirs() {
            let Ok(rd) = fs::read_dir(dir.join("thumbnailers")) else {
                continue;
            };
            let mut files: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "thumbnailer"))
                .collect();
            files.sort();
            for f in files {
                let Some(t) = fs::read_to_string(&f)
                    .ok()
                    .and_then(|s| parse_thumbnailer(&s))
                else {
                    continue;
                };
                for m in &t.mimes {
                    map.entry(m.clone()).or_insert_with(|| t.clone());
                }
            }
        }
        map
    })
}

/// The thumbnailer for a MIME type or one of its parents.
pub fn thumbnailer_for(mime: &str) -> Option<&'static Thumbnailer> {
    let all = thumbnailers();
    if all.is_empty() {
        return None;
    }
    crate::mime::MimeDb::global()
        .with_parents(mime)
        .iter()
        .filter(|m| m.as_str() != "application/octet-stream" && m.as_str() != "text/plain")
        .find_map(|m| all.get(m))
}

/// Whether an external thumbnailer handles this name (cached by extension).
pub fn has_thumbnailer_for_name(name: &str) -> bool {
    static BY_EXT: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    if thumbnailers().is_empty() {
        return false;
    }
    let Some(ext) = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
    else {
        return false;
    };
    let map = BY_EXT.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = map.lock().ok().and_then(|m| m.get(&ext).copied()) {
        return v;
    }
    let v = crate::mime::MimeDb::global()
        .type_for_name(&format!("x.{ext}"))
        .is_some_and(|m| thumbnailer_for(&m).is_some());
    if let Ok(mut m) = map.lock() {
        m.insert(ext, v);
    }
    v
}

fn expand(exec: &str, path: &Path, uri: &str, out: &Path, px: u32) -> Vec<String> {
    exec.split_whitespace()
        .map(|arg| {
            let mut s = String::new();
            let mut chars = arg.chars().peekable();
            while let Some(c) = chars.next() {
                if c != '%' {
                    s.push(c);
                    continue;
                }
                match chars.next() {
                    Some('u') => s.push_str(uri),
                    Some('i') => s.push_str(&path.to_string_lossy()),
                    Some('o') => s.push_str(&out.to_string_lossy()),
                    Some('s') => s.push_str(&px.to_string()),
                    Some('%') => s.push('%'),
                    _ => {}
                }
            }
            s
        })
        .filter(|a| !a.is_empty())
        .collect()
}

/// Runs the external thumbnailer for `path` and returns its image.
pub fn run_thumbnailer(t: &Thumbnailer, path: &Path, uri: &str, px: u32) -> Option<RgbaImage> {
    // The thumbnailer writes the PNG there: in /tmp another user could pre-create the
    // (predictable) folder or a symlink, so prefer the private runtime dir and check
    // ownership either way.
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("vexel-thumb-{}", std::process::id()));
    if !private_dir(&dir) || !owned_private_dir(&dir) {
        return None;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let out = dir.join(format!("{n}.png"));
    let args = expand(&t.exec, path, uri, &out, px);
    let (prog, rest) = args.split_first()?;
    // Own process group: on timeout the whole group goes (thumbnailer scripts run
    // their real work in a child that would otherwise keep running).
    let mut child = Command::new(prog)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let start = Instant::now();
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if start.elapsed() > THUMBNAILER_TIMEOUT => {
                // SAFETY: kill(2) on the group we created above.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break false,
        }
    };
    let img = ok
        .then(|| image::open(&out).ok())
        .flatten()
        .map(|i| fit(i.to_rgba8(), px));
    let _ = fs::remove_file(&out);
    img
}

/// Thumbnail for a file we cannot decode ourselves: shared cache, then the
/// external thumbnailer (result stored in the cache, failures remembered).
pub fn external_thumbnail(path: &Path, meta: &fs::Metadata, px: u32) -> Option<RgbaImage> {
    let flavor = Flavor::for_px(px);
    let slot = Slot::new(path, meta)?;
    if let Some(img) = slot.lookup(flavor) {
        return Some(fit(img, px));
    }
    if slot.failed() || meta.len() > MAX_THUMBNAILER_BYTES {
        return None;
    }
    let mime = crate::mime::MimeDb::global().type_for_path(path);
    let t = thumbnailer_for(&mime)?;
    match run_thumbnailer(t, path, &slot.uri, flavor.px()) {
        Some(img) => {
            slot.store(flavor, &img);
            Some(fit(img, px))
        }
        None => {
            slot.mark_failed();
            None
        }
    }
}

// ---------------------------------------------------------------------------
// MD5 (RFC 1321) — only for cache file names, so no extra dependency.
// ---------------------------------------------------------------------------

pub fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..].copy_from_slice(&d0.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(d: [u8; 16]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn md5_vectors() {
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(md5(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            )),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
        // Example from the thumbnail spec.
        assert_eq!(
            thumb_name("file:///home/jens/photos/me.png"),
            "c6ee772d9e49320e97ec29a7eb5b1697.png"
        );
    }

    #[test]
    fn parse_and_expand() {
        let t = parse_thumbnailer(
            "[Thumbnailer Entry]\nTryExec=sh\nExec=sh -c x %i %o %s %u\nMimeType=video/mp4;video/webm;\n",
        )
        .expect("sh exists");
        assert_eq!(t.mimes, vec!["video/mp4", "video/webm"]);
        let args = expand(
            &t.exec,
            Path::new("/a/b.mp4"),
            "file:///a/b.mp4",
            Path::new("/t/o.png"),
            256,
        );
        assert_eq!(
            args,
            [
                "sh",
                "-c",
                "x",
                "/a/b.mp4",
                "/t/o.png",
                "256",
                "file:///a/b.mp4"
            ]
        );
    }

    #[test]
    fn cache_roundtrip() {
        let base = std::env::temp_dir().join(format!("vexel-xdgthumb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let dest = base.join("large").join("x.png");
        let img = RgbaImage::from_pixel(4, 3, image::Rgba([1, 2, 3, 255]));
        write_png(&dest, &img, "file:///f", 42, 7).unwrap();
        assert_eq!(
            read_valid(&dest, "file:///f", 42).unwrap().dimensions(),
            (4, 3)
        );
        assert!(read_valid(&dest, "file:///f", 43).is_none());
        assert!(read_valid(&dest, "file:///g", 42).is_none());
        let _ = fs::remove_dir_all(&base);
    }
}
