//! Project-wide search (Ctrl+Shift+F) off the UI thread: every query gets a generation
//! number, a newer query (or `cancel`) makes older workers stop at the next file, and only
//! results of the current generation are delivered. A socketpair wakes the event loop.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crate::editor::{search_project, SearchLimits, SearchResult};

pub struct ProjectSearch {
    generation: Arc<AtomicU64>,
    tx: Sender<(u64, SearchResult)>,
    rx: Receiver<(u64, SearchResult)>,
    wake_tx: Option<UnixStream>,
    wake_rx: Option<UnixStream>,
    /// A search is running whose results have not arrived yet.
    pub pending: bool,
}

impl ProjectSearch {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let (wake_tx, wake_rx) = match UnixStream::pair() {
            Ok((a, b)) => {
                let _ = a.set_nonblocking(true);
                let _ = b.set_nonblocking(true);
                (Some(a), Some(b))
            }
            Err(_) => (None, None),
        };
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            tx,
            rx,
            wake_tx,
            wake_rx,
            pending: false,
        }
    }

    /// Readable when results are waiting (add to the `poll()` set).
    pub fn wake_fd(&self) -> Option<RawFd> {
        self.wake_rx.as_ref().map(|s| s.as_raw_fd())
    }

    /// Starts a search for `query`, superseding any running one. An empty query yields no
    /// hits without spawning a thread.
    pub fn start(&mut self, root: PathBuf, query: String) {
        let gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if query.trim().is_empty() {
            self.pending = false;
            let _ = self.tx.send((gen, SearchResult::default()));
            self.wake();
            return;
        }
        self.pending = true;
        let generation = self.generation.clone();
        let tx = self.tx.clone();
        let wake = self.wake_tx.as_ref().and_then(|w| w.try_clone().ok());
        let spawned = std::thread::Builder::new()
            .name("edit-proj-search".into())
            .spawn(move || {
                let cancelled = || generation.load(Ordering::Relaxed) != gen;
                let result = search_project(&root, &query, SearchLimits::default(), &cancelled);
                if !cancelled() {
                    let _ = tx.send((gen, result));
                    if let Some(mut w) = wake {
                        let _ = w.write_all(&[1]);
                    }
                }
            });
        if spawned.is_err() {
            self.pending = false;
        }
    }

    /// Drops any running search and its results.
    pub fn cancel(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.pending = false;
    }

    /// Latest result of the current generation, if one arrived.
    pub fn poll(&mut self) -> Option<SearchResult> {
        if let Some(mut r) = self.wake_rx.as_ref() {
            let mut buf = [0u8; 64];
            while matches!(r.read(&mut buf), Ok(n) if n > 0) {}
        }
        let current = self.generation.load(Ordering::SeqCst);
        let mut latest = None;
        while let Ok((gen, result)) = self.rx.try_recv() {
            if gen == current {
                latest = Some(result);
            }
        }
        if latest.is_some() {
            self.pending = false;
        }
        latest
    }

    fn wake(&self) {
        if let Some(mut w) = self.wake_tx.as_ref() {
            let _ = w.write_all(&[1]);
        }
    }
}
