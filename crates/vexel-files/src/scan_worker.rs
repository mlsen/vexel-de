//! Background re-reads of directories that changed on disk (inotify).
//!
//! A download or an unpack in a big folder makes the watcher report a change every
//! 1.5 s; re-reading it on the UI thread would stall typing and scrolling each time.
//! These reloads run here instead, the pane keeps its old listing until the new one
//! arrives. Navigation and reloads after the app's own operations stay synchronous:
//! code right after them relies on the new listing (selecting the pasted file, the
//! folder one came from, ...).
//!
//! Ordering: every listing a pane takes over is stamped with a sequence number drawn
//! *before* its scan started ([`next_seq`]). A background result only replaces a
//! listing with an older stamp, so it can never undo a newer synchronous reload.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};

use crate::fs_ops::{scan_directory, FileEntry};

static SEQ: AtomicU64 = AtomicU64::new(1);

/// Monotonic stamp for "a scan of some directory starts now".
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Reads `dir` the way a pane shows it: the home trash merges every volume trash, and
/// trash entries get their original location / deletion date.
pub fn scan_listing(dir: &Path) -> Result<Vec<FileEntry>, String> {
    let mut all = scan_directory(dir)?;
    if dir == crate::trash::home_trash().files {
        // The trash place shows every trash (USB sticks and other drives keep their
        // own .Trash-UID), as the count and "Empty" do.
        for t in crate::trash::all_trash_dirs().into_iter().skip(1) {
            if let Ok(more) = scan_directory(&t.files) {
                all.extend(more);
            }
        }
    }
    if crate::trash::is_trash_files_dir(dir) {
        crate::trash::annotate(&mut all);
    }
    Ok(all)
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
                let result = scan_listing(&dir);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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
