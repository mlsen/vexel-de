//! Directory reads off the UI thread.
//!
//! [`ScanWorker`]: re-reads of directories that changed on disk (inotify). A
//! download or an unpack in a big folder makes the watcher report a change every
//! 1.5 s; re-reading it on the UI thread would stall typing and scrolling each time.
//! These reloads run here instead, the pane keeps its old listing until the new one
//! arrives.
//!
//! [`ListingJob`]: navigation. Each one reads on its own thread, so a hung mount
//! (NFS, sshfs) neither freezes the window nor holds up the next navigation. The
//! pane waits a few milliseconds for it (a normal folder is in by then and opens as
//! before), otherwise keeps its old listing until the job is done; a newer
//! navigation replaces the job (latest wins).
//!
//! Reloads after the app's own operations stay synchronous: code right after them
//! relies on the new listing (selecting the pasted file, ...).
//!
//! Ordering: every listing a pane takes over is stamped with a sequence number drawn
//! *before* its scan started ([`next_seq`]). A background result only replaces a
//! listing with an older stamp, so it can never undo a newer synchronous reload.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::fs_ops::{scan_directory, FileEntry};

static SEQ: AtomicU64 = AtomicU64::new(1);

/// Monotonic stamp for "a scan of some directory starts now".
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Reads `dir` the way a pane shows it: the home trash merges every volume trash, and
/// trash entries get their original location / deletion date.
pub fn scan_listing(dir: &Path) -> Result<Vec<FileEntry>, String> {
    let Some(trash) = crate::trash::trash_for_files(dir) else {
        return scan_directory(dir);
    };
    let trashes = if trash.topdir.is_none() {
        if let Some(base) = dir.parent() {
            vexel_protocol::sys::trash::check_layout(base, None).map_err(|e| e.to_string())?;
        }
        // The trash place shows every trash (USB sticks and other drives keep their
        // own .Trash-UID), as the count and "Empty" do.
        crate::trash::all_trash_dirs()
    } else {
        vec![trash]
    };
    let mut all = scan_directory(dir)?;
    for t in trashes.iter().skip(1) {
        if let Ok(more) = scan_directory(&t.files) {
            all.extend(more);
        }
    }
    crate::trash::annotate(&mut all, &trashes);
    Ok(all)
}

/// The error a read reports when it panicked (the worker lives on).
fn panicked_error() -> String {
    vexel_i18n::t("files.err.read_crashed")
}

type Reader = fn(&Path) -> Result<Vec<FileEntry>, String>;

/// `read`, with a panic turned into an error result.
fn read_guarded(read: Reader, dir: &Path) -> Result<Vec<FileEntry>, String> {
    crate::guard::catch("rescan", || read(dir)).unwrap_or_else(|| Err(panicked_error()))
}

pub struct ScanResult {
    pub dir: PathBuf,
    pub seq: u64,
    pub result: Result<Vec<FileEntry>, String>,
}

#[derive(Default)]
struct Queue {
    /// At most one entry per directory (a newer request replaces the older one).
    pending: VecDeque<(PathBuf, u64)>,
    shutdown: bool,
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

pub struct ScanWorker {
    queue: Shared,
    rx: Receiver<ScanResult>,
}

impl Drop for ScanWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.shutdown = true;
        }
        cvar.notify_all();
    }
}

impl ScanWorker {
    pub fn spawn() -> Self {
        Self::spawn_with(scan_listing)
    }

    fn spawn_with(read: Reader) -> Self {
        let queue: Shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let q = Arc::clone(&queue);
        let spawned = std::thread::Builder::new()
            .name("vexel-rescan".into())
            .spawn(move || loop {
                let (dir, seq) = {
                    let (lock, cvar) = &*q;
                    let Ok(mut g) = lock.lock() else { return };
                    loop {
                        if g.shutdown {
                            return;
                        }
                        if let Some(job) = g.pending.pop_front() {
                            break job;
                        }
                        g = match cvar.wait(g) {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                    }
                };
                let result = read_guarded(read, &dir);
                if tx.send(ScanResult { dir, seq, result }).is_err() {
                    return;
                }
                crate::waker::wake();
            });
        if spawned.is_err() {
            // Without the thread nothing would ever answer: mark it shut down so
            // `request` reports that and the caller reloads synchronously.
            if let Ok(mut g) = queue.0.lock() {
                g.shutdown = true;
            }
        }
        Self { queue, rx }
    }

    /// Queues a re-read of `dir`; replaces a not yet started request for the same
    /// directory. Returns false if the worker is not running (caller must reload
    /// synchronously).
    pub fn request(&self, dir: PathBuf) -> bool {
        let (lock, cvar) = &*self.queue;
        let Ok(mut q) = lock.lock() else {
            return false;
        };
        if q.shutdown {
            return false;
        }
        let seq = next_seq();
        if let Some(slot) = q.pending.iter_mut().find(|(d, _)| *d == dir) {
            slot.1 = seq;
        } else {
            q.pending.push_back((dir, seq));
        }
        drop(q);
        cvar.notify_one();
        true
    }

    /// Finished scans, oldest first.
    pub fn take_ready(&self) -> Vec<ScanResult> {
        self.rx.try_iter().collect()
    }
}

/// What a [`ListingJob`] found.
#[derive(Clone)]
pub struct Loaded {
    /// False if the target is no folder (navigating there is a no-op).
    pub is_dir: bool,
    pub result: Result<Vec<FileEntry>, String>,
}

type Slot = Arc<(Mutex<Option<Loaded>>, Condvar)>;

/// One directory read for navigation, on its own thread (see the module docs).
pub struct ListingJob {
    pub dir: PathBuf,
    /// [`next_seq`] stamp drawn before the read started.
    pub seq: u64,
    pub started: Instant,
    slot: Slot,
}

impl ListingJob {
    pub fn start(dir: PathBuf) -> Arc<Self> {
        let seq = next_seq();
        let slot: Slot = Arc::new((Mutex::new(None), Condvar::new()));
        let job = Arc::new(Self {
            dir: dir.clone(),
            seq,
            started: Instant::now(),
            slot: Arc::clone(&slot),
        });
        let read = move || {
            crate::guard::catch("listing", || Loaded {
                is_dir: dir.is_dir(),
                result: scan_listing(&dir),
            })
            .unwrap_or_else(|| Loaded {
                is_dir: true,
                result: Err(panicked_error()),
            })
        };
        let finish = |slot: &Slot, loaded: Loaded| {
            let (lock, cvar) = &**slot;
            if let Ok(mut g) = lock.lock() {
                *g = Some(loaded);
            }
            cvar.notify_all();
        };
        let thread_slot = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("vexel-listing".into())
            .spawn(move || {
                finish(&thread_slot, read());
                crate::waker::wake();
            });
        if let Err(e) = spawned {
            // No thread: the closure was dropped unrun. Report it as a read error
            // rather than blocking the UI thread on the folder.
            finish(
                &slot,
                Loaded {
                    is_dir: true,
                    result: Err(e.to_string()),
                },
            );
        }
        job
    }

    /// The result, once the read is done.
    pub fn result(&self) -> Option<Loaded> {
        self.slot.0.lock().ok().and_then(|g| g.clone())
    }

    /// Waits up to `timeout` for the result.
    pub fn wait(&self, timeout: Duration) -> Option<Loaded> {
        let (lock, cvar) = &*self.slot;
        let g = lock.lock().ok()?;
        let (g, _) = cvar.wait_timeout_while(g, timeout, |r| r.is_none()).ok()?;
        g.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_survives_a_panicking_read() {
        fn read(dir: &Path) -> Result<Vec<FileEntry>, String> {
            if dir.ends_with("bad") {
                panic!("bad decode");
            }
            Ok(Vec::new())
        }
        let w = ScanWorker::spawn_with(read);
        let mut got = Vec::new();
        for dir in ["/x/bad", "/x/good"] {
            assert!(w.request(PathBuf::from(dir)));
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let mut ready = w.take_ready();
                if !ready.is_empty() {
                    got.append(&mut ready);
                    break;
                }
                assert!(Instant::now() < deadline, "no answer for {dir}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(got.len(), 2);
        assert!(got[0].result.is_err());
        assert_eq!(got[1].dir, Path::new("/x/good"));
        assert!(got[1].result.is_ok());
    }

    #[test]
    fn listing_job_reads_off_thread_and_flags_non_dirs() {
        let dir = std::env::temp_dir().join(format!("vexel-listing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.txt"), "x").unwrap();

        let before = next_seq();
        let job = ListingJob::start(dir.clone());
        assert!(job.seq > before);
        let got = job.wait(Duration::from_secs(10)).expect("listing");
        assert!(got.is_dir);
        let names: Vec<_> = got.result.unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["b.txt"]);
        assert!(job.result().is_some());

        let file = ListingJob::start(dir.join("b.txt"));
        let got = file.wait(Duration::from_secs(10)).expect("result");
        assert!(!got.is_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rescans_in_background_with_increasing_stamps() {
        let dir = std::env::temp_dir().join(format!("vexel-rescan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();

        let before = next_seq();
        let w = ScanWorker::spawn();
        assert!(w.request(dir.clone()));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut got = Vec::new();
        while got.is_empty() && Instant::now() < deadline {
            got = w.take_ready();
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got.len(), 1);
        let r = &got[0];
        assert_eq!(r.dir, dir);
        assert!(r.seq > before);
        let names: Vec<_> = r.result.as_ref().unwrap().iter().map(|e| &e.name).collect();
        assert_eq!(names, ["a.txt"]);
    }
}
