//! Background copy / move jobs with byte progress, cancellation and conflict questions.
//!
//! A job runs on its own thread. It first measures the sources (bytes + items), then copies
//! or moves them, reporting [`JobEvent::Progress`] at most every ~80 ms. When a target name
//! already exists it sends [`JobEvent::Conflict`] and blocks until the UI answers through
//! [`JobHandle::answer`] (or cancels). Same-filesystem moves are plain renames.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crate::fs_ops::unique_dest_path;

const CHUNK: usize = 1 << 20;
const PROGRESS_EVERY: Duration = Duration::from_millis(80);
const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    /// Replace the existing file (directories are merged).
    Replace,
    Skip,
    /// Keep both: the incoming item gets a free name like `name (1).ext`.
    KeepBoth,
    Cancel,
}

#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub is_dir: bool,
    pub size: u64,
    pub modified_secs: i64,
}

impl EntryInfo {
    fn of(path: &Path) -> Option<Self> {
        let m = fs::symlink_metadata(path).ok()?;
        Some(Self {
            is_dir: m.is_dir(),
            size: if m.is_dir() { 0 } else { m.len() },
            modified_secs: m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        })
    }
}

#[derive(Debug, Clone)]
pub struct ConflictQuestion {
    pub job_id: u64,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub src_info: Option<EntryInfo>,
    pub dst_info: Option<EntryInfo>,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub done_items: usize,
    pub total_items: usize,
    pub current: String,
    /// Time spent waiting for conflict answers (excluded from the transfer rate).
    pub waiting: Duration,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.done_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        } else if self.total_items > 0 {
            (self.done_items as f32 / self.total_items as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

#[derive(Debug)]
pub enum JobEvent {
    Progress { job_id: u64, progress: Progress },
    Conflict(ConflictQuestion),
    Done(JobResult),
}

#[derive(Debug, Default)]
pub struct JobResult {
    pub job_id: u64,
    /// Directories whose listing changed.
    pub dirs: Vec<PathBuf>,
    pub count: usize,
    pub first_name: Option<String>,
    /// `(new_path, original_path)` of moved items, for undo.
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub errors: Vec<String>,
    pub cancelled: bool,
    /// Status line for the end of the job, instead of the generic one.
    pub summary: Option<String>,
}

#[derive(Debug, Clone)]
pub struct JobSpec {
    pub sources: Vec<PathBuf>,
    pub dst_dir: PathBuf,
    pub is_move: bool,
    /// Name in `dst_dir` for a single source (restoring a snapshot version as a
    /// copy); `None` keeps the source's name.
    pub dst_name: Option<std::ffi::OsString>,
}

/// UI side of a running job.
pub struct JobHandle {
    pub id: u64,
    pub verb: String,
    pub started: Instant,
    pub progress: Progress,
    cancel: Arc<AtomicBool>,
    answer_tx: Sender<(ConflictChoice, bool)>,
}

impl JobHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        // Unblock a worker that waits for a conflict answer.
        let _ = self.answer_tx.send((ConflictChoice::Cancel, true));
    }

    pub fn answer(&self, choice: ConflictChoice, apply_to_all: bool) {
        let _ = self.answer_tx.send((choice, apply_to_all));
    }

    /// Bytes per second since the job started.
    pub fn rate(&self) -> f64 {
        let secs = self
            .started
            .elapsed()
            .saturating_sub(self.progress.waiting)
            .as_secs_f64();
        if secs < 0.3 {
            0.0
        } else {
            self.progress.done_bytes as f64 / secs
        }
    }

    /// Estimated remaining time, once there is enough signal.
    pub fn eta(&self) -> Option<Duration> {
        let rate = self.rate();
        if rate <= 1.0 || self.progress.total_bytes == 0 {
            return None;
        }
        let left = self
            .progress
            .total_bytes
            .saturating_sub(self.progress.done_bytes);
        Some(Duration::from_secs_f64(left as f64 / rate))
    }
}

pub fn spawn_job(id: u64, spec: JobSpec, verb: String, events: Sender<JobEvent>) -> JobHandle {
    let cancel = Arc::new(AtomicBool::new(false));
    let (answer_tx, answer_rx) = mpsc::channel();
    let worker_cancel = cancel.clone();
    let _ = std::thread::Builder::new()
        .name("vexel-fileop".into())
        .spawn(move || {
            let mut w = Worker {
                id,
                cancel: worker_cancel,
                events,
                answers: answer_rx,
                policy_file: None,
                policy_dir: None,
                progress: Progress::default(),
                last_report: Instant::now() - PROGRESS_EVERY,
            };
            let result = w.run(spec);
            let _ = w.events.send(JobEvent::Done(result));
            crate::waker::wake();
        });
    JobHandle {
        id,
        verb,
        started: Instant::now(),
        progress: Progress::default(),
        cancel,
        answer_tx,
    }
}

/// Progress / cancel access for a job that is not a copy or move (archives, ...).
pub struct TaskCtx {
    id: u64,
    cancel: Arc<AtomicBool>,
    events: Sender<JobEvent>,
    pub progress: Progress,
    last_report: Instant,
}

impl TaskCtx {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// The flag behind [`Self::cancelled`], for code that cannot borrow the context.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Sends the progress at most every [`PROGRESS_EVERY`] (always when `force`).
    pub fn report(&mut self, force: bool) {
        if force || self.last_report.elapsed() >= PROGRESS_EVERY {
            self.last_report = Instant::now();
            let _ = self.events.send(JobEvent::Progress {
                job_id: self.id,
                progress: self.progress.clone(),
            });
        }
    }
}

/// Runs `task` as a job: it shows in the status bar with progress and can be
/// cancelled like copies; `task` returns the result the UI gets when it ends.
pub fn spawn_task<F>(id: u64, verb: String, events: Sender<JobEvent>, task: F) -> JobHandle
where
    F: FnOnce(&mut TaskCtx) -> JobResult + Send + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    // Tasks ask no questions; the channel only keeps `JobHandle` uniform.
    let (answer_tx, _answer_rx) = mpsc::channel();
    let mut ctx = TaskCtx {
        id,
        cancel: cancel.clone(),
        events,
        progress: Progress::default(),
        last_report: Instant::now() - PROGRESS_EVERY,
    };
    let _ = std::thread::Builder::new()
        .name("vexel-task".into())
        .spawn(move || {
            let mut result = task(&mut ctx);
            result.job_id = id;
            let _ = ctx.events.send(JobEvent::Done(result));
            crate::waker::wake();
        });
    JobHandle {
        id,
        verb,
        started: Instant::now(),
        progress: Progress::default(),
        cancel,
        answer_tx,
    }
}

#[cfg(test)]
pub fn test_task_ctx(events: Sender<JobEvent>) -> TaskCtx {
    TaskCtx {
        id: 0,
        cancel: Arc::new(AtomicBool::new(false)),
        events,
        progress: Progress::default(),
        last_report: Instant::now(),
    }
}

struct Worker {
    id: u64,
    cancel: Arc<AtomicBool>,
    events: Sender<JobEvent>,
    answers: Receiver<(ConflictChoice, bool)>,
    /// "Apply to all" answers, separately for files and directories.
    policy_file: Option<ConflictChoice>,
    policy_dir: Option<ConflictChoice>,
    progress: Progress,
    last_report: Instant,
}

#[derive(Debug)]
enum Abort {
    Cancelled,
}

impl Worker {
    /// FIFOs are recreated (reading one would block until a writer appears);
    /// sockets and device nodes cannot be copied as data and are an error.
    fn copy_special(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &fs::Metadata,
        replace: bool,
    ) -> io::Result<()> {
        use std::os::unix::fs::FileTypeExt;
        self.progress.done_items += 1;
        // Sockets and devices are an error, not skipped: a move to another drive
        // would otherwise delete the source after "copying" nothing.
        if replace && meta.file_type().is_fifo() {
            let _ = remove_any(dst);
        }
        crate::fs_ops::copy_special_node(src, dst, meta)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn report(&mut self, force: bool) {
        if force || self.last_report.elapsed() >= PROGRESS_EVERY {
            self.last_report = Instant::now();
            let _ = self.events.send(JobEvent::Progress {
                job_id: self.id,
                progress: self.progress.clone(),
            });
        }
    }

    fn ask(&mut self, src: &Path, dst: &Path) -> ConflictChoice {
        let src_info = EntryInfo::of(src);
        let dst_info = EntryInfo::of(dst);
        let src_dir = src_info.as_ref().is_some_and(|i| i.is_dir);
        let dst_dir = dst_info.as_ref().is_some_and(|i| i.is_dir);
        let is_dir = src_dir && dst_dir;
        // A file against a folder (or the reverse) is always asked: "replace all"
        // given for files must not silently delete whole folders.
        let mixed = src_dir != dst_dir;
        let policy = if mixed {
            None
        } else if is_dir {
            self.policy_dir
        } else {
            self.policy_file
        };
        if let Some(p) = policy {
            return p;
        }
        self.report(true);
        let _ = self.events.send(JobEvent::Conflict(ConflictQuestion {
            job_id: self.id,
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            src_info,
            dst_info,
        }));
        crate::waker::wake();
        let asked_at = Instant::now();
        let (choice, all) = self
            .answers
            .recv()
            .unwrap_or((ConflictChoice::Cancel, true));
        self.progress.waiting += asked_at.elapsed();
        if choice == ConflictChoice::Cancel {
            self.cancel.store(true, Ordering::SeqCst);
        }
        if all && !mixed {
            if is_dir {
                self.policy_dir = Some(choice);
            } else {
                self.policy_file = Some(choice);
            }
        }
        choice
    }

    fn run(&mut self, spec: JobSpec) -> JobResult {
        let mut res = JobResult {
            job_id: self.id,
            dirs: vec![spec.dst_dir.clone()],
            ..Default::default()
        };
        res.first_name = spec
            .sources
            .first()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());

        // Measure first so the progress bar has a total. Same-fs moves count items only.
        for src in &spec.sources {
            let (bytes, items) = measure(src, 0);
            if !(spec.is_move && same_device(src, &spec.dst_dir)) {
                self.progress.total_bytes += bytes;
            }
            self.progress.total_items += items;
            if self.cancelled() {
                break;
            }
        }
        self.report(true);

        for src in &spec.sources {
            if self.cancelled() {
                res.cancelled = true;
                break;
            }
            let Some(name) = spec
                .dst_name
                .clone()
                .filter(|_| spec.sources.len() == 1)
                .or_else(|| src.file_name().map(|n| n.to_os_string()))
            else {
                continue;
            };
            if src == &spec.dst_dir || spec.dst_dir.starts_with(src) || inside(&spec.dst_dir, src) {
                res.errors
                    .push(vexel_i18n::t("files.status.cannot_move_into_self"));
                continue;
            }
            let same_place = src.parent() == Some(spec.dst_dir.as_path())
                || same_entry(src, &spec.dst_dir.join(&name));
            if spec.is_move && same_place {
                continue;
            }
            if spec.is_move && crate::fs_ops::is_mount_point(src) {
                res.errors.push(format!(
                    "{}: {}",
                    name.to_string_lossy(),
                    vexel_i18n::t("files.err.mount_point_move")
                ));
                continue;
            }
            if let Some(p) = src.parent() {
                let pb = p.to_path_buf();
                if !res.dirs.contains(&pb) {
                    res.dirs.push(pb);
                }
            }
            self.progress.current = name.to_string_lossy().into_owned();
            let mut dst = spec.dst_dir.join(&name);
            let mut replace = false;
            if fs::symlink_metadata(&dst).is_ok() {
                // Copying onto itself (paste / duplicate in the same folder): always keep both.
                let choice = if !spec.is_move && same_place {
                    ConflictChoice::KeepBoth
                } else {
                    self.ask(src, &dst)
                };
                match choice {
                    ConflictChoice::Cancel => {
                        res.cancelled = true;
                        break;
                    }
                    ConflictChoice::Skip => {
                        let (bytes, items) = measure(src, 0);
                        self.progress.done_bytes += bytes;
                        self.progress.done_items += items;
                        continue;
                    }
                    ConflictChoice::KeepBoth => {
                        dst = unique_dest_path(&spec.dst_dir, &name.to_string_lossy());
                    }
                    ConflictChoice::Replace => replace = true,
                }
            }
            let outcome = if spec.is_move {
                self.move_one(src, &dst, replace)
            } else {
                self.copy_tree(src, &dst, replace, 0)
            };
            match outcome {
                Ok(Ok(())) => {
                    res.count += 1;
                    if spec.is_move && !replace {
                        res.moved.push((dst.clone(), src.clone()));
                    }
                    if res.count == 1 {
                        res.first_name = dst.file_name().map(|n| n.to_string_lossy().into_owned());
                    }
                }
                Ok(Err(e)) => res.errors.push(format!("{}: {e}", name.to_string_lossy())),
                Err(Abort::Cancelled) => {
                    res.cancelled = true;
                    break;
                }
            }
        }
        if self.cancelled() {
            res.cancelled = true;
        }
        self.report(true);
        res
    }

    fn move_one(&mut self, src: &Path, dst: &Path, replace: bool) -> Result<io::Result<()>, Abort> {
        let src_is_dir = fs::symlink_metadata(src)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        let dst_is_dir = fs::symlink_metadata(dst)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if replace && src_is_dir && dst_is_dir {
            // Merge: move the children one by one, then drop the emptied source.
            let rd = match fs::read_dir(src) {
                Ok(rd) => rd,
                Err(e) => return Ok(Err(e)),
            };
            for entry in rd.flatten() {
                if self.cancelled() {
                    return Err(Abort::Cancelled);
                }
                let child_dst = dst.join(entry.file_name());
                let mut child_replace = false;
                let mut target = child_dst.clone();
                if same_entry(&entry.path(), &child_dst) {
                    continue;
                }
                if fs::symlink_metadata(&child_dst).is_ok() {
                    match self.ask(&entry.path(), &child_dst) {
                        ConflictChoice::Cancel => return Err(Abort::Cancelled),
                        ConflictChoice::Skip => continue,
                        ConflictChoice::KeepBoth => {
                            target = unique_dest_path(dst, &entry.file_name().to_string_lossy());
                        }
                        ConflictChoice::Replace => child_replace = true,
                    }
                }
                if let Err(e) = self.move_one(&entry.path(), &target, child_replace)? {
                    return Ok(Err(e));
                }
            }
            let _ = fs::remove_dir(src);
            return Ok(Ok(()));
        }
        if same_entry(src, dst) {
            return Ok(Ok(()));
        }
        // A file (or link) replacing a file is one atomic rename. Removing the target
        // first would lose it when the move then fails (source folder not writable,
        // copy to another drive cancelled, ...). Only a folder that is in the way, or
        // a file in the way of a folder, has to go first.
        let in_place = replace && !src_is_dir && !dst_is_dir;
        if replace && !in_place {
            if let Err(e) = remove_any(dst) {
                return Ok(Err(e));
            }
        }
        match fs::rename(src, dst) {
            Ok(()) => {
                let (_, items) = measure(dst, 0);
                self.progress.done_items += items;
                self.report(false);
                Ok(Ok(()))
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                // Other filesystem: copy, then delete the source. A failed or cancelled
                // copy is removed again, unless the old target is still there (replaced
                // in place: the copy only renames over it once it is complete).
                match self.copy_tree(src, dst, in_place, 0) {
                    Ok(Ok(())) => Ok(remove_any(src)),
                    Ok(Err(e)) => {
                        if !in_place {
                            let _ = remove_any(dst);
                        }
                        Ok(Err(e))
                    }
                    Err(abort) => {
                        if !in_place {
                            let _ = remove_any(dst);
                        }
                        Err(abort)
                    }
                }
            }
            Err(e) => Ok(Err(e)),
        }
    }

    fn copy_tree(
        &mut self,
        src: &Path,
        dst: &Path,
        replace: bool,
        depth: usize,
    ) -> Result<io::Result<()>, Abort> {
        if depth >= MAX_DEPTH {
            return Ok(Err(io::Error::other("maximum directory depth exceeded")));
        }
        if self.cancelled() {
            return Err(Abort::Cancelled);
        }
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => return Ok(Err(e)),
        };
        if meta.file_type().is_symlink() {
            let target = match fs::read_link(src) {
                Ok(t) => t,
                Err(e) => return Ok(Err(e)),
            };
            if replace {
                let _ = remove_any(dst);
            }
            self.progress.done_items += 1;
            return Ok(std::os::unix::fs::symlink(target, dst));
        }
        if meta.is_dir() {
            if dst.starts_with(src) {
                return Ok(Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cannot copy a directory into itself",
                )));
            }
            let mut dst_exists = fs::symlink_metadata(dst).is_ok();
            if dst_exists && !fs::symlink_metadata(dst).is_ok_and(|m| m.is_dir()) {
                // A file (or a symlink, which is not followed) is in the way of a
                // directory: replacing removes it.
                if let Err(e) = remove_any(dst) {
                    return Ok(Err(e));
                }
                dst_exists = false;
            }
            if let Err(e) = fs::create_dir_all(dst) {
                return Ok(Err(e));
            }
            self.progress.done_items += 1;
            let rd = match fs::read_dir(src) {
                Ok(rd) => rd,
                Err(e) => return Ok(Err(e)),
            };
            for entry in rd.flatten() {
                let child_src = entry.path();
                let mut child_dst = dst.join(entry.file_name());
                let mut child_replace = false;
                if dst_exists && fs::symlink_metadata(&child_dst).is_ok() {
                    match self.ask(&child_src, &child_dst) {
                        ConflictChoice::Cancel => return Err(Abort::Cancelled),
                        ConflictChoice::Skip => {
                            let (bytes, items) = measure(&child_src, 0);
                            self.progress.done_bytes += bytes;
                            self.progress.done_items += items;
                            continue;
                        }
                        ConflictChoice::KeepBoth => {
                            child_dst = unique_dest_path(dst, &entry.file_name().to_string_lossy());
                        }
                        ConflictChoice::Replace => child_replace = true,
                    }
                }
                if let Err(e) = self.copy_tree(&child_src, &child_dst, child_replace, depth + 1)? {
                    return Ok(Err(e));
                }
            }
            // Only now: a read-only source folder (e.g. from /nix/store) would
            // otherwise make its copy read-only before the children are in.
            // An existing folder we merged into keeps its permissions.
            if !dst_exists {
                let _ = fs::set_permissions(dst, meta.permissions());
            }
            return Ok(Ok(()));
        }
        if !meta.file_type().is_file() {
            return Ok(self.copy_special(src, dst, &meta, replace));
        }
        self.copy_file(src, dst, &meta, replace)
    }

    fn copy_file(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &fs::Metadata,
        replace: bool,
    ) -> Result<io::Result<()>, Abort> {
        // Write next to the target and rename at the end: a cancelled or failed copy never
        // leaves a half file under the real name, and a replace is atomic.
        let tmp = partial_path(dst, self.id);
        let res = (|| -> Result<io::Result<()>, Abort> {
            let mut input = match File::open(src) {
                Ok(f) => f,
                Err(e) => return Ok(Err(e)),
            };
            // Exclusive (a second copy of the same name gets its own temp file) and
            // private until the real permissions are set at the end.
            let mut output = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
            {
                Ok(f) => f,
                Err(e) => return Ok(Err(e)),
            };
            let mut buf = vec![0u8; CHUNK];
            loop {
                if self.cancelled() {
                    return Err(Abort::Cancelled);
                }
                let n = match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Ok(Err(e)),
                };
                if let Err(e) = output.write_all(&buf[..n]) {
                    return Ok(Err(e));
                }
                self.progress.done_bytes += n as u64;
                self.report(false);
            }
            let _ = output.set_permissions(meta.permissions());
            if let Ok(mtime) = meta.modified() {
                let _ = output.set_modified(mtime);
            }
            if let Err(e) = output.sync_all() {
                return Ok(Err(e));
            }
            Ok(Ok(()))
        })();
        match res {
            Ok(Ok(())) => {
                if !replace {
                    self.progress.done_items += 1;
                    let res = crate::fs_ops::rename_noreplace(&tmp, dst).map_err(|e| {
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "target appeared while copying",
                            )
                        } else {
                            e
                        }
                    });
                    if res.is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                    return Ok(res);
                }
                if replace
                    && fs::symlink_metadata(dst)
                        .map(|m| m.is_dir())
                        .unwrap_or(false)
                {
                    if let Err(e) = crate::fs_ops::remove_dir_all_force(dst) {
                        let _ = fs::remove_file(&tmp);
                        return Ok(Err(e));
                    }
                }
                self.progress.done_items += 1;
                Ok(fs::rename(&tmp, dst))
            }
            other => {
                let _ = fs::remove_file(&tmp);
                other
            }
        }
    }
}

/// Temp name next to `dst`, unique per process, job and call, and never longer
/// than the 255 bytes a file name may have (the target name is shortened in it).
fn partial_path(dst: &Path, job: u64) -> PathBuf {
    use std::sync::atomic::AtomicU64;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let suffix = format!(".{:x}-{job:x}-{n:x}.part", std::process::id());
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut keep = name.len().min(255 - 1 - suffix.len());
    while !name.is_char_boundary(keep) {
        keep -= 1;
    }
    dst.with_file_name(format!(".{}{suffix}", &name[..keep]))
}

/// Same file or folder (device + inode), e.g. reached through a symlinked folder.
fn same_entry(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

/// `dir` is `src` or lies below it once symlinks are resolved.
fn inside(dir: &Path, src: &Path) -> bool {
    match (fs::canonicalize(dir), fs::canonicalize(src)) {
        (Ok(d), Ok(s)) => fs::symlink_metadata(src).is_ok_and(|m| m.is_dir()) && d.starts_with(s),
        _ => false,
    }
}

fn remove_any(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        crate::fs_ops::remove_dir_all_force(path)
    } else {
        fs::remove_file(path)
    }
}

fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev(),
        _ => false,
    }
}

/// `(bytes, items)` below `path` without following symlinks.
pub fn measure(path: &Path, depth: usize) -> (u64, usize) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (0, 0);
    };
    if !meta.is_dir() {
        return (
            if meta.file_type().is_symlink() {
                0
            } else {
                meta.len()
            },
            1,
        );
    }
    let mut bytes = 0;
    let mut items = 1;
    if depth < MAX_DEPTH {
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                let (b, i) = measure(&e.path(), depth + 1);
                bytes += b;
                items += i;
            }
        }
    }
    (bytes, items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "vexel-fileops-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Runs a job to completion, answering every conflict with `answer`.
    fn run(spec: JobSpec, answer: (ConflictChoice, bool)) -> (JobResult, usize) {
        let (tx, rx) = mpsc::channel();
        let handle = spawn_job(1, spec, "x".into(), tx);
        let mut asked = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("job hung") {
                JobEvent::Progress { .. } => {}
                JobEvent::Conflict(_) => {
                    asked += 1;
                    handle.answer(answer.0, answer.1);
                }
                JobEvent::Done(r) => return (r, asked),
            }
        }
    }

    #[test]
    fn copies_tree_with_progress_totals() {
        let root = tmpdir("copy");
        let src = root.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), vec![1u8; 3000]).unwrap();
        fs::write(src.join("sub/b.bin"), vec![2u8; CHUNK + 17]).unwrap();
        let dst = root.join("dst");
        fs::create_dir_all(&dst).unwrap();
        let (res, asked) = run(
            JobSpec {
                sources: vec![src.clone()],
                dst_dir: dst.clone(),
                is_move: false,
                dst_name: None,
            },
            (ConflictChoice::Skip, false),
        );
        assert_eq!(asked, 0);
        assert!(res.errors.is_empty(), "{:?}", res.errors);
        assert_eq!(res.count, 1);
        assert_eq!(
            fs::read(dst.join("src/sub/b.bin")).unwrap().len(),
            CHUNK + 17
        );
        let leftovers: Vec<_> = fs::read_dir(dst.join("src/sub"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn restores_from_a_read_only_tree_under_a_new_name() {
        use std::os::unix::fs::PermissionsExt;
        let root = tmpdir("restore");
        let snap = root.join("snap");
        fs::create_dir_all(&snap).unwrap();
        fs::write(snap.join("doc.txt"), "old").unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        fs::File::options()
            .write(true)
            .open(snap.join("doc.txt"))
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        fs::set_permissions(snap.join("doc.txt"), fs::Permissions::from_mode(0o640)).unwrap();
        fs::set_permissions(&snap, fs::Permissions::from_mode(0o555)).unwrap();
        let live = root.join("live");
        fs::create_dir_all(&live).unwrap();
        fs::write(live.join("doc.txt"), "current").unwrap();
        let (res, asked) = run(
            JobSpec {
                sources: vec![snap.join("doc.txt")],
                dst_dir: live.clone(),
                is_move: false,
                dst_name: Some("doc (Snapshot).txt".into()),
            },
            (ConflictChoice::Cancel, false),
        );
        assert_eq!((asked, res.count), (0, 1));
        assert_eq!(res.first_name.as_deref(), Some("doc (Snapshot).txt"));
        let copy = live.join("doc (Snapshot).txt");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "old");
        let meta = fs::metadata(&copy).unwrap();
        assert_eq!(meta.modified().unwrap(), mtime);
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::read_to_string(live.join("doc.txt")).unwrap(), "current");
        // Back under its own name: the existing file is asked about.
        let (res, asked) = run(
            JobSpec {
                sources: vec![snap.join("doc.txt")],
                dst_dir: live.clone(),
                is_move: false,
                dst_name: None,
            },
            (ConflictChoice::Replace, false),
        );
        assert_eq!((asked, res.count), (1, 1));
        assert_eq!(fs::read_to_string(live.join("doc.txt")).unwrap(), "old");
        assert!(snap.join("doc.txt").exists());
        fs::set_permissions(&snap, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn conflict_answers_skip_replace_keep_both() {
        let root = tmpdir("conflict");
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("f.txt"), "new").unwrap();
        fs::write(b.join("f.txt"), "old").unwrap();
        let spec = JobSpec {
            sources: vec![a.join("f.txt")],
            dst_dir: b.clone(),
            is_move: false,
            dst_name: None,
        };

        let (res, asked) = run(spec.clone(), (ConflictChoice::Skip, false));
        assert_eq!((asked, res.count), (1, 0));
        assert_eq!(fs::read_to_string(b.join("f.txt")).unwrap(), "old");

        let (res, _) = run(spec.clone(), (ConflictChoice::KeepBoth, false));
        assert_eq!(res.count, 1);
        assert_eq!(fs::read_to_string(b.join("f (1).txt")).unwrap(), "new");

        let (res, _) = run(spec, (ConflictChoice::Replace, false));
        assert_eq!(res.count, 1);
        assert_eq!(fs::read_to_string(b.join("f.txt")).unwrap(), "new");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn move_merges_directories_and_records_undo() {
        let root = tmpdir("merge");
        let a = root.join("a/dir");
        let b = root.join("b/dir");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("one"), "1").unwrap();
        fs::write(b.join("two"), "2").unwrap();
        let (res, asked) = run(
            JobSpec {
                sources: vec![a.clone()],
                dst_dir: root.join("b"),
                is_move: true,
                dst_name: None,
            },
            (ConflictChoice::Replace, true),
        );
        assert_eq!(asked, 1);
        assert!(res.errors.is_empty(), "{:?}", res.errors);
        assert!(b.join("one").exists() && b.join("two").exists());
        assert!(!a.exists());

        // A plain move is recorded for undo.
        fs::write(root.join("a/solo"), "s").unwrap();
        let (res, _) = run(
            JobSpec {
                sources: vec![root.join("a/solo")],
                dst_dir: root.join("b"),
                is_move: true,
                dst_name: None,
            },
            (ConflictChoice::Skip, false),
        );
        assert_eq!(res.moved, vec![(root.join("b/solo"), root.join("a/solo"))]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn duplicate_in_same_folder_never_asks() {
        let root = tmpdir("dup");
        fs::write(root.join("x.md"), "x").unwrap();
        let (res, asked) = run(
            JobSpec {
                sources: vec![root.join("x.md")],
                dst_dir: root.clone(),
                is_move: false,
                dst_name: None,
            },
            (ConflictChoice::Cancel, false),
        );
        assert_eq!((asked, res.count), (0, 1));
        assert!(root.join("x (1).md").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cancel_on_conflict_stops_the_job() {
        let root = tmpdir("cancel");
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        for n in ["1", "2"] {
            fs::write(a.join(n), n).unwrap();
            fs::write(b.join(n), "old").unwrap();
        }
        let (res, asked) = run(
            JobSpec {
                sources: vec![a.join("1"), a.join("2")],
                dst_dir: b.clone(),
                is_move: false,
                dst_name: None,
            },
            (ConflictChoice::Cancel, false),
        );
        assert_eq!(asked, 1);
        assert!(res.cancelled);
        assert_eq!(fs::read_to_string(b.join("2")).unwrap(), "old");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_replacing_move_keeps_the_existing_target() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return; // root may rename out of a read-only folder
        }
        let root = tmpdir("replacefail");
        let (locked, dst) = (root.join("locked"), root.join("dst"));
        fs::create_dir_all(&locked).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(locked.join("f.txt"), "new").unwrap();
        fs::write(dst.join("f.txt"), "old").unwrap();
        // Entries cannot be moved out of a read-only folder: the rename fails.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let (res, asked) = run(
            JobSpec {
                sources: vec![locked.join("f.txt")],
                dst_dir: dst.clone(),
                is_move: true,
                dst_name: None,
            },
            (ConflictChoice::Replace, false),
        );
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(asked, 1);
        assert_eq!(res.errors.len(), 1, "{:?}", res.errors);
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(locked.join("f.txt")).unwrap(), "new");

        // With a writable source the same move replaces the file.
        let (res, _) = run(
            JobSpec {
                sources: vec![locked.join("f.txt")],
                dst_dir: dst.clone(),
                is_move: true,
                dst_name: None,
            },
            (ConflictChoice::Replace, false),
        );
        assert!(res.errors.is_empty(), "{:?}", res.errors);
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "new");
        assert!(!locked.join("f.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_through_symlinked_folder_onto_itself_keeps_the_file() {
        let root = tmpdir("selfmove");
        fs::create_dir_all(root.join("real")).unwrap();
        fs::write(root.join("real/a.txt"), "keep").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let spec = JobSpec {
            sources: vec![root.join("link/a.txt")],
            dst_dir: root.join("real"),
            is_move: true,
            dst_name: None,
        };
        let (r, asked) = run(spec, (ConflictChoice::Replace, true));
        assert_eq!(asked, 0);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read_to_string(root.join("real/a.txt")).unwrap(), "keep");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_all_for_files_still_asks_before_replacing_a_folder() {
        let root = tmpdir("mixed");
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(dst.join("b/inner")).unwrap();
        fs::write(src.join("a"), "new a").unwrap();
        fs::write(src.join("b"), "file b").unwrap();
        fs::write(dst.join("a"), "old a").unwrap();
        fs::write(dst.join("b/inner/keep"), "folder content").unwrap();
        let spec = JobSpec {
            sources: vec![src.join("a"), src.join("b")],
            dst_dir: dst.clone(),
            is_move: false,
            dst_name: None,
        };
        // "Replace, for all" on the first question; the folder must still be asked.
        let (_, asked) = run(spec, (ConflictChoice::Replace, true));
        assert_eq!(asked, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn copies_read_only_folders_and_fifos() {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        let root = tmpdir("ro");
        let src = root.join("ro");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/f"), "x").unwrap();
        let c = std::ffi::CString::new(src.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        fs::set_permissions(src.join("sub"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o555)).unwrap();
        let dst = root.join("dst");
        fs::create_dir_all(&dst).unwrap();
        let spec = JobSpec {
            sources: vec![src.clone()],
            dst_dir: dst.clone(),
            is_move: false,
            dst_name: None,
        };
        let (r, _) = run(spec, (ConflictChoice::Cancel, true));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read_to_string(dst.join("ro/sub/f")).unwrap(), "x");
        assert!(fs::symlink_metadata(dst.join("ro/pipe"))
            .unwrap()
            .file_type()
            .is_fifo());
        let mode = fs::metadata(dst.join("ro")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o555);
        for d in [&src, &src.join("sub"), &dst.join("ro"), &dst.join("ro/sub")] {
            let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o755));
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn long_names_copy_and_sockets_are_not_lost() {
        let root = tmpdir("long");
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let long = format!("{}.mkv", "ä".repeat(120)); // 244 bytes
        fs::write(src.join(&long), "v").unwrap();
        let sock = src.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let spec = JobSpec {
            sources: vec![src.join(&long), sock.clone()],
            dst_dir: dst.clone(),
            is_move: false,
            dst_name: None,
        };
        let (r, _) = run(spec, (ConflictChoice::Cancel, true));
        assert_eq!(fs::read_to_string(dst.join(&long)).unwrap(), "v");
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(!dst.join("s.sock").exists());
        assert!(sock.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
