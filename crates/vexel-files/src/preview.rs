//! Content previews for the quick look dialog (Space) and the preview panel (F9):
//! images scaled to fit, the beginning of text files, folder summaries, and for
//! other types the freedesktop thumbnail if one can be made.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};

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
    started: std::time::Instant,
}

/// When the worker started its current job (`None` while idle). A job stuck on a hung
/// network mount must not block every later preview behind it.
static WORKER_BUSY_SINCE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// After this long on one job, new previews get their own thread.
const WORKER_STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

fn worker_stuck() -> bool {
    WORKER_BUSY_SINCE
        .lock()
        .ok()
        .and_then(|g| *g)
        .is_some_and(|t| t.elapsed() >= WORKER_STUCK_AFTER)
}

fn set_worker_busy(busy: bool) {
    if let Ok(mut g) = WORKER_BUSY_SINCE.lock() {
        *g = busy.then(std::time::Instant::now);
    }
}

/// A queued preview. It holds the result cell weakly: once the UI drops every clone of
/// the [`Preview`] (selection moved on), the job is skipped instead of decoded.
struct Job {
    path: PathBuf,
    max_px: u32,
    cell: Weak<OnceLock<Content>>,
}

type JobQueue = (Mutex<Vec<Job>>, Condvar);

/// The single preview worker. Newest request first: holding an arrow key decodes the
/// image the selection ends on next, not every image passed on the way, and never
/// many at once.
fn worker_queue() -> Option<&'static JobQueue> {
    static QUEUE: OnceLock<Option<&'static JobQueue>> = OnceLock::new();
    *QUEUE.get_or_init(|| {
        let q: &'static JobQueue = Box::leak(Box::new((Mutex::new(Vec::new()), Condvar::new())));
        std::thread::Builder::new()
            .name("vexel-preview".into())
            .spawn(move || run_worker(q))
            .ok()
            .map(|_| q)
    })
}

fn run_worker(q: &'static JobQueue) {
    let (lock, cvar) = q;
    loop {
        let job = {
            let Ok(mut jobs) = lock.lock() else { return };
            loop {
                jobs.retain(|j| j.cell.strong_count() > 0);
                if let Some(j) = jobs.pop() {
                    break j;
                }
                jobs = match cvar.wait(jobs) {
                    Ok(j) => j,
                    Err(_) => return,
                };
            }
        };
        let Some(cell) = job.cell.upgrade() else {
            continue;
        };
        set_worker_busy(true);
        let content = load_guarded(&job.path, job.max_px);
        // Cleared on the panic path too (`load_guarded` returns), or every later
        // preview would think the worker hangs.
        set_worker_busy(false);
        let _ = cell.set(content);
        drop(cell);
        crate::waker::wake();
    }
}

impl Preview {
    pub fn load(path: PathBuf, max_px: u32) -> Self {
        let cell = Arc::new(OnceLock::new());
        let job = Job {
            path: path.clone(),
            max_px,
            cell: Arc::downgrade(&cell),
        };
        match worker_queue().filter(|_| !worker_stuck()) {
            Some((lock, cvar)) => {
                if let Ok(mut jobs) = lock.lock() {
                    jobs.push(job);
                }
                cvar.notify_one();
            }
            None => {
                // No worker thread, or it is stuck (e.g. on a hung network mount):
                // load on a one-off thread.
                let c = cell.clone();
                let _ = std::thread::Builder::new()
                    .name("vexel-preview".into())
                    .spawn(move || {
                        let _ = c.set(load_guarded(&job.path, job.max_px));
                        crate::waker::wake();
                    });
            }
        }
        Self {
            path,
            cell,
            started: std::time::Instant::now(),
        }
    }

    pub fn content(&self) -> Option<&Content> {
        self.cell.get()
    }

    /// Still loading, and only for a few seconds: drives the spinner without
    /// repainting forever when a load hangs (the result wakes the loop anyway).
    pub fn loading_recently(&self) -> bool {
        self.cell.get().is_none() && self.started.elapsed() < std::time::Duration::from_secs(3)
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

/// [`load_content`]; a panic (a bad image decode, ...) shows no preview instead of
/// killing the worker and leaving the preview loading forever.
fn load_guarded(path: &Path, max_px: u32) -> Content {
    crate::guard::catch("preview", || load_content(path, max_px)).unwrap_or(Content::None)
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
    fn worker_loads_the_latest_and_skips_dropped_requests() {
        let base = std::env::temp_dir().join(format!("vexel-preview-w-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let (a, b) = (base.join("a.txt"), base.join("b.txt"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let first = Preview::load(a, 64);
        let weak = Arc::downgrade(&first.cell);
        drop(first);
        let second = Preview::load(b, 64);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while second.content().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = fs::remove_dir_all(&base);
        assert!(matches!(second.content(), Some(Content::Text { text, .. }) if text == "b"));
        // The dropped request is not kept alive by the queue.
        assert!(weak.upgrade().is_none());
    }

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
