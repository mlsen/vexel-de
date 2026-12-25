//! Background copy / move jobs with byte progress, cancellation and conflict questions.
//!
//! A job runs on its own thread. It first measures the sources (bytes + items), then copies
//! or moves them, reporting [`JobEvent::Progress`] at most every ~80 ms. When a target name
//! already exists it sends [`JobEvent::Conflict`] and blocks until the UI answers through
//! [`JobHandle::answer`] (or cancels). Same-filesystem moves are plain renames; a move to
//! another drive copies everything, makes the drive write it out once, and only then
//! deletes the sources.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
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
    /// The first result; selected when it is the only one.
    pub first: Option<PathBuf>,
    /// `(new_path, original_path)` of moved items, for undo.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// `(trash_path, original_path)` of trashed items, for undo.
    pub trashed: Vec<(PathBuf, PathBuf)>,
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
    /// Folder and selection of the pane the job was started from.
    pub started_in: PathBuf,
    pub selection: HashSet<PathBuf>,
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
            let mut w = Worker::new(id, worker_cancel, events, answer_rx);
            // A job that panicked must still end, or the window would wait for it.
            let result = crate::guard::catch("fileop", || w.run(spec)).unwrap_or_else(crashed);
            let _ = w.events.send(JobEvent::Done(JobResult {
                job_id: id,
                ..result
            }));
            crate::waker::wake();
        });
    JobHandle {
        id,
        verb,
        started: Instant::now(),
        progress: Progress::default(),
        started_in: PathBuf::new(),
        selection: HashSet::new(),
        cancel,
        answer_tx,
    }
}

/// Cancels `jobs` and waits up to `max` for them to clean up.
pub fn stop_jobs(jobs: &mut Vec<JobHandle>, events: &Receiver<JobEvent>, max: Duration) {
    for job in jobs.iter() {
        job.cancel();
    }
    let end = Instant::now() + max;
    while !jobs.is_empty() {
        match events.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(JobEvent::Done(res)) => jobs.retain(|j| j.id != res.job_id),
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

fn crashed() -> JobResult {
    JobResult {
        errors: vec![vexel_i18n::t("files.err.job_crashed")],
        ..Default::default()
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
            let result = crate::guard::catch("task", || task(&mut ctx)).unwrap_or_else(crashed);
            let _ = ctx.events.send(JobEvent::Done(JobResult {
                job_id: id,
                ..result
            }));
            crate::waker::wake();
        });
    JobHandle {
        id,
        verb,
        started: Instant::now(),
        progress: Progress::default(),
        started_in: PathBuf::new(),
        selection: HashSet::new(),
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

/// Moves `src` to the free name `dst` as part of a task, also to another drive. A cancel
/// is `ErrorKind::Interrupted`; the source is whole then.
pub fn move_item(src: &Path, dst: &Path, ctx: &mut TaskCtx) -> io::Result<()> {
    if crate::fs_ops::is_mount_point(src) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            vexel_i18n::t("files.err.mount_point_move"),
        ));
    }
    let mut w = Worker::new(
        ctx.id,
        ctx.cancel.clone(),
        ctx.events.clone(),
        mpsc::channel().1,
    );
    w.progress = std::mem::take(&mut ctx.progress);
    w.renames_only = true;
    let res = w.move_one(src, dst, false);
    let (_, errors) = w.finish();
    ctx.progress = w.progress;
    match (res, errors.into_iter().next()) {
        (Err(Abort::Cancelled), _) => Err(io::Error::from(io::ErrorKind::Interrupted)),
        (Ok(Err(e)), _) => Err(e),
        (Ok(Ok(())), Some(e)) => Err(io::Error::other(e)),
        (Ok(Ok(())), None) => Ok(()),
    }
}

/// Folder levels [`remove_tree`] keeps open; what is deeper goes in one step.
const OPEN_LEVELS: usize = 100;

/// Deletes `path` with everything below it, as part of a task. A cancel is
/// `ErrorKind::Interrupted`. Read-only folders of ours are emptied too, symlinks are
/// never followed, mounted drives stay.
pub fn remove_tree(path: &Path, ctx: &mut TaskCtx) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        remove_dir_level(path, ctx, 0)?;
    } else {
        fs::remove_file(path)?;
    }
    ctx.progress.done_items += 1;
    ctx.report(false);
    Ok(())
}

fn remove_dir_level(dir: &Path, ctx: &mut TaskCtx, level: usize) -> io::Result<()> {
    if crate::fs_ops::is_mount_point(dir) {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            vexel_i18n::t("files.err.mount_point_delete"),
        ));
    }
    if level >= OPEN_LEVELS {
        return crate::fs_ops::remove_dir_all_force(dir);
    }
    let open = || {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
    };
    let handle = match open() {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            crate::fs_ops::set_mode(dir, 0o700)?;
            open()?
        }
        other => other?,
    };
    // Entries are reached through the open folder, not by path: a folder swapped for a
    // link meanwhile cannot lead the deletion somewhere else.
    let base = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
    let mut unlocked = false;
    for entry in list_dir(&base)? {
        if ctx.cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let is_dir = entry.file_type()?.is_dir();
        let child = base.join(entry.file_name());
        let mut remove = || {
            if is_dir {
                remove_dir_level(&child, ctx, level + 1)
            } else {
                fs::remove_file(&child)
            }
        };
        let mut res = remove();
        if !unlocked
            && res
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
        {
            // Nothing can be unlinked from a folder without write permission.
            unlocked = true;
            handle.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
            res = remove();
        }
        match res {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        ctx.progress.done_items += 1;
        ctx.report(false);
    }
    drop(handle);
    fs::remove_dir(dir)
}

/// A cross-drive move is only complete after sync, while both trees still match
/// what was read and written. Another job may have taken the target in the meantime.
struct PendingMove {
    src: PathBuf,
    dst: PathBuf,
    source: u64,
    target: u64,
}

impl PendingMove {
    fn record_target(&mut self, path: &Path) -> io::Result<()> {
        self.target = self
            .target
            .wrapping_add(stamp(&fs::symlink_metadata(path)?));
        Ok(())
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
    /// The current source moves by renaming: it counts as one item, not measured.
    renames_only: bool,
    /// Folders on drives that must write out what was copied there, opened before that:
    /// `syncfs` only tells of write errors since then. `None` if it cannot be opened.
    unsynced: Vec<(PathBuf, Option<File>)>,
    copied_away: Vec<PendingMove>,
    /// Gather both tree stamps while copying, without walking the trees again.
    copying: Option<PendingMove>,
    /// Sources merged into another folder (deleted if empty) and the mode to put back
    /// otherwise.
    emptied: Vec<(PathBuf, Option<u32>)>,
}

#[derive(Debug)]
enum Abort {
    Cancelled,
}

impl Worker {
    fn new(
        id: u64,
        cancel: Arc<AtomicBool>,
        events: Sender<JobEvent>,
        answers: Receiver<(ConflictChoice, bool)>,
    ) -> Self {
        Self {
            id,
            cancel,
            events,
            answers,
            policy_file: None,
            policy_dir: None,
            progress: Progress::default(),
            last_report: Instant::now() - PROGRESS_EVERY,
            renames_only: false,
            unsynced: Vec::new(),
            copied_away: Vec::new(),
            copying: None,
            emptied: Vec::new(),
        }
    }

    fn measure(&self, path: &Path) -> (u64, usize) {
        measure(path, &self.cancel)
    }

    /// Counts a skipped source as done.
    fn skip(&mut self, src: &Path) {
        let (bytes, items) = if self.renames_only {
            (0, 1)
        } else {
            self.measure(src)
        };
        self.progress.done_bytes += bytes;
        self.progress.done_items += items;
    }

    fn needs_sync(&mut self, dir: &Path) {
        if !self.unsynced.iter().any(|(d, _)| same_device(dir, d)) {
            self.unsynced
                .push((dir.to_path_buf(), File::open(dir).ok()));
        }
    }

    /// Ends the job: once the other drive has written everything out (one sync for all
    /// files, one per file made many small files crawl), the moved sources go, except
    /// those changed since they were copied: that can be long ago in a big job. Returns
    /// the sources that are still there and the errors.
    fn finish(&mut self) -> (Vec<PathBuf>, Vec<String>) {
        let (mut left, mut errors) = (Vec::new(), Vec::new());
        let mut away = std::mem::take(&mut self.copied_away);
        if !self.unsynced.is_empty() {
            self.progress.current = vexel_i18n::t("files.ops.flushing");
            self.report(true);
        }
        for (dir, open) in std::mem::take(&mut self.unsynced) {
            if let Err(e) = sync_drive(open.as_ref()) {
                errors.push(format!("{}: {e}", dir.display()));
            }
        }
        if errors.is_empty() {
            // A search may have selected a folder and one of its children. Check the
            // parent first, so removing its child does not change it before the check.
            away.sort_by_key(|item| item.src.as_os_str().len());
            for PendingMove {
                src,
                dst,
                source,
                target,
            } in away
            {
                if !tree_stamp(&dst).is_ok_and(|now| now == target) {
                    errors.push(vexel_i18n::tf(
                        "files.err.target_changed",
                        &[("path", &dst.display().to_string())],
                    ));
                    left.push(src);
                    continue;
                }
                match tree_stamp(&src) {
                    Ok(now) if now == source => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound && !exists(&src) => continue,
                    _ => {
                        errors.push(vexel_i18n::tf(
                            "files.err.source_changed",
                            &[("path", &src.display().to_string())],
                        ));
                        left.push(src);
                        continue;
                    }
                }
                match remove_any(&src) {
                    // Gone already, with a folder around it that was moved as well.
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        errors.push(format!("{}: {e}", src.display()));
                        left.push(src);
                    }
                    _ => {}
                }
            }
        } else {
            left = away.into_iter().map(|item| item.src).collect();
        }
        for (dir, ro_mode) in std::mem::take(&mut self.emptied) {
            if fs::remove_dir(&dir).is_err() {
                if let Some(mode) = ro_mode {
                    let _ = crate::fs_ops::set_mode(&dir, mode);
                }
            }
        }
        (left, errors)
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
        // Measure first so the progress bar has a total. What moves by renaming counts
        // as one item: walking it would take far longer than the move.
        for src in &spec.sources {
            if self.cancelled() {
                break;
            }
            let (bytes, items) = if spec.is_move && same_device(src, &spec.dst_dir) {
                (0, 1)
            } else {
                self.measure(src)
            };
            self.progress.total_bytes += bytes;
            self.progress.total_items += items;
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
            // Gone (cut and pasted before, deleted since): nothing to ask about.
            if let Err(e) = fs::symlink_metadata(src) {
                res.errors.push(source_error(src, &e));
                continue;
            }
            let same_dev = same_device(src, &spec.dst_dir);
            self.renames_only = spec.is_move && same_dev;
            if !same_dev {
                self.needs_sync(&spec.dst_dir);
            }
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
                        self.skip(src);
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
                        res.first = Some(dst.clone());
                    }
                }
                Ok(Err(e)) => res.errors.push(format!("{}: {e}", name.to_string_lossy())),
                Err(Abort::Cancelled) => {
                    res.cancelled = true;
                    break;
                }
            }
        }
        let (left, errors) = self.finish();
        res.count -= spec.sources.iter().filter(|s| left.contains(s)).count();
        res.moved.retain(|(_, src)| !left.contains(src));
        res.errors.extend(errors);
        if self.cancelled() {
            res.cancelled = true;
        }
        self.report(true);
        res
    }

    fn move_one(&mut self, src: &Path, dst: &Path, replace: bool) -> Result<io::Result<()>, Abort> {
        // A source that is gone (cut, already pasted once) must fail before anything
        // happens to the target.
        let src_is_dir = match fs::symlink_metadata(src) {
            Ok(m) => m.is_dir(),
            Err(e) => return Ok(Err(e)),
        };
        if replace && src_is_dir && is_real_dir(dst) {
            // Merge: move the children one by one, then drop the emptied source.
            let ro_mode = crate::fs_ops::make_own_dir_writable(src);
            let res = self.merge_children(src, dst);
            self.progress.done_items += 1;
            self.emptied.push((src.to_path_buf(), ro_mode));
            return res;
        }
        if same_entry(src, dst) {
            return Ok(Ok(()));
        }
        match place(src, dst, replace, self.id) {
            Ok(()) => {
                // On some filesystems (overlayfs) device numbers differ although
                // renaming works: then it was measured.
                let (bytes, items) = if self.renames_only {
                    (0, 1)
                } else {
                    self.measure(dst)
                };
                self.progress.done_bytes += bytes;
                self.progress.done_items += items;
                self.report(false);
                Ok(Ok(()))
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                // Other filesystem: copy; `finish` deletes the source. The copy only
                // gets its real name once it is complete, so a failed or cancelled one
                // has nothing to clean up there: whatever has that name is not ours.
                if self.renames_only {
                    // Not measured (bind mounts have the same device number).
                    let (bytes, items) = self.measure(src);
                    self.progress.total_bytes += bytes;
                    self.progress.total_items += items.saturating_sub(1);
                }
                self.needs_sync(dst.parent().unwrap_or(dst));
                self.copying = Some(PendingMove {
                    src: src.to_path_buf(),
                    dst: dst.to_path_buf(),
                    source: 0,
                    target: 0,
                });
                let copied = if src_is_dir {
                    self.copy_dir_staged(src, dst, replace, 0)?
                } else {
                    self.copy_tree(src, dst, replace, 0)?
                };
                if let Some(mut item) = self.copying.take().filter(|_| copied.is_ok()) {
                    if let Err(e) = item.record_target(dst) {
                        return Ok(Err(e));
                    }
                    self.copied_away.push(item);
                }
                Ok(copied)
            }
            Err(e) => Ok(Err(e)),
        }
    }

    fn merge_children(&mut self, src: &Path, dst: &Path) -> Result<io::Result<()>, Abort> {
        let entries = match list_dir(src) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        if self.renames_only {
            self.progress.total_items += entries.len();
        }
        for entry in entries {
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
                    ConflictChoice::Skip => {
                        self.skip(&entry.path());
                        continue;
                    }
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
        Ok(Ok(()))
    }

    /// Copies `src` to `dst`. With `replace` a folder merges into an existing folder;
    /// anything else that is there is only replaced by a complete copy. Without it
    /// `dst` must not exist.
    fn copy_tree(
        &mut self,
        src: &Path,
        dst: &Path,
        replace: bool,
        depth: usize,
    ) -> Result<io::Result<()>, Abort> {
        if depth >= MAX_DEPTH {
            return Ok(Err(io::Error::other(vexel_i18n::t("files.err.too_deep"))));
        }
        if self.cancelled() {
            return Err(Abort::Cancelled);
        }
        let meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => return Ok(Err(e)),
        };
        if meta.is_dir() {
            if dst.starts_with(src) {
                return Ok(Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    vexel_i18n::t("files.err.copy_into_self"),
                )));
            }
            return if replace && is_real_dir(dst) {
                // An existing folder we merge into keeps its permissions.
                self.progress.done_items += 1;
                self.copy_children(src, dst, true, depth)
            } else if replace {
                // A file (or a symlink, which is not followed) is in the way.
                self.copy_dir_staged(src, dst, true, depth)
            } else {
                self.copy_dir_new(src, dst, depth)
            };
        }
        if let Some(item) = &mut self.copying {
            item.source = item.source.wrapping_add(stamp(&meta));
        }
        if meta.file_type().is_file() {
            return self.copy_file(src, dst, &meta, replace);
        }
        // Symlinks, FIFOs, ...: made under a temp name as well, so replacing something
        // does not lose it when this fails.
        self.progress.done_items += 1;
        let tmp = partial_path(dst, self.id);
        let made = if meta.file_type().is_symlink() {
            fs::read_link(src).and_then(|t| std::os::unix::fs::symlink(t, &tmp))
        } else {
            // FIFOs are recreated (reading one would block until a writer appears).
            // Sockets and devices are an error, not skipped: a move to another drive
            // would otherwise delete the source after "copying" nothing.
            crate::fs_ops::copy_special_node(src, &tmp, &meta)
        };
        Ok(made.and_then(|()| {
            place(&tmp, dst, replace, self.id).inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })
        }))
    }

    /// Copies the folder `src` to `dst`, which must not exist yet.
    fn copy_dir_new(
        &mut self,
        src: &Path,
        dst: &Path,
        depth: usize,
    ) -> Result<io::Result<()>, Abort> {
        let made = fs::symlink_metadata(src).and_then(|m| {
            fs::create_dir(dst).map_err(target_appeared)?;
            Ok(m)
        });
        let meta = match made {
            Ok(m) => m,
            Err(e) => return Ok(Err(e)),
        };
        if let Some(item) = &mut self.copying {
            item.source = item.source.wrapping_add(stamp(&meta));
        }
        self.progress.done_items += 1;
        let res = self.copy_children(src, dst, false, depth)?;
        if res.is_ok() {
            // Only now: a read-only source folder (e.g. from /nix/store) would
            // otherwise make its copy read-only before the children are in.
            let _ = fs::set_permissions(dst, meta.permissions());
        }
        Ok(res)
    }

    /// [`Self::copy_dir_new`] under a temp name next to `dst`, renamed once it is
    /// complete. On error or cancel only the temp folder is removed.
    fn copy_dir_staged(
        &mut self,
        src: &Path,
        dst: &Path,
        replace: bool,
        depth: usize,
    ) -> Result<io::Result<()>, Abort> {
        let tmp = partial_path(dst, self.id);
        if fs::symlink_metadata(&tmp).is_ok() {
            return Ok(Err(io::Error::from(io::ErrorKind::AlreadyExists)));
        }
        let res = self.copy_dir_new(src, &tmp, depth);
        let res = match res {
            Ok(Ok(())) => Ok(place(&tmp, dst, replace, self.id)),
            other => other,
        };
        if !matches!(res, Ok(Ok(()))) {
            let _ = remove_any(&tmp);
        }
        res
    }

    /// `merge`: `dst` was there before, so names in it may be taken.
    fn copy_children(
        &mut self,
        src: &Path,
        dst: &Path,
        merge: bool,
        depth: usize,
    ) -> Result<io::Result<()>, Abort> {
        let entries = match list_dir(src) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        for entry in entries {
            let child_src = entry.path();
            let mut child_dst = dst.join(entry.file_name());
            let mut child_replace = false;
            if merge && fs::symlink_metadata(&child_dst).is_ok() {
                match self.ask(&child_src, &child_dst) {
                    ConflictChoice::Cancel => return Err(Abort::Cancelled),
                    ConflictChoice::Skip => {
                        self.skip(&child_src);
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
            if let Some(item) = &mut self.copying {
                if let Err(e) = item.record_target(&child_dst) {
                    return Ok(Err(e));
                }
            }
        }
        Ok(Ok(()))
    }

    fn copy_file(
        &mut self,
        src: &Path,
        dst: &Path,
        meta: &fs::Metadata,
        replace: bool,
    ) -> Result<io::Result<()>, Abort> {
        let mut input = match File::open(src) {
            Ok(f) => f,
            Err(e) => return Ok(Err(e)),
        };
        // Write next to the target and rename at the end: a cancelled or failed copy never
        // leaves a half file under the real name, and a replace is atomic.
        let tmp = partial_path(dst, self.id);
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
        let res = match self.copy_data(&mut input, &mut output, meta) {
            Ok(Ok(())) => {
                self.progress.done_items += 1;
                Ok(place(&tmp, dst, replace, self.id))
            }
            other => other,
        };
        if !matches!(res, Ok(Ok(()))) {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    fn copy_data(
        &mut self,
        input: &mut File,
        output: &mut File,
        meta: &fs::Metadata,
    ) -> Result<io::Result<()>, Abort> {
        // On btrfs, XFS, ...: share the data instead of copying it.
        if unsafe { libc::ioctl(output.as_raw_fd(), libc::FICLONE, input.as_raw_fd()) } == 0 {
            self.progress.done_bytes += meta.len();
            self.report(false);
        } else {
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
        }
        let _ = output.set_permissions(meta.permissions());
        if let Ok(mtime) = meta.modified() {
            let _ = output.set_modified(mtime);
        }
        Ok(Ok(()))
    }
}

/// Every entry of `dir`. A read error half way is an error: taking the short list for
/// the whole folder would let a move delete files it never copied.
fn list_dir(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    fs::read_dir(dir)?.collect()
}

/// Changes when the file is written to, or an entry of the folder comes or goes.
fn stamp(meta: &fs::Metadata) -> u64 {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    let mut h = std::hash::DefaultHasher::new();
    let len = if meta.is_dir() { 0 } else { meta.len() };
    // A replacement may have the old size and mtime (e.g. rsync preserves them).
    // ctime would also change when we remove another hard link in this same job.
    (
        meta.dev(),
        meta.ino(),
        meta.created().ok(),
        meta.mode(),
        len,
        meta.modified().ok(),
    )
        .hash(&mut h);
    h.finish()
}

/// Sum of the [`stamp`]s of `path` and everything below it.
fn tree_stamp(path: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    let mut sum = stamp(&meta);
    if meta.is_dir() {
        for entry in list_dir(path)? {
            sum = sum.wrapping_add(tree_stamp(&entry.path())?);
        }
    }
    Ok(sum)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn source_error(src: &Path, e: &io::Error) -> String {
    if e.kind() == io::ErrorKind::NotFound {
        vexel_i18n::tf(
            "files.err.source_gone",
            &[("path", &src.display().to_string())],
        )
    } else {
        format!("{}: {e}", src.display())
    }
}

/// Makes the drive of an open folder write out everything; reports write errors since
/// it was opened.
fn sync_drive(dir: Option<&File>) -> io::Result<()> {
    let Some(f) = dir else {
        // A folder one may write to but not read: write out all drives instead.
        unsafe { libc::sync() };
        return Ok(());
    };
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A folder itself, not a link to one.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn target_appeared(e: io::Error) -> io::Error {
    if e.kind() == io::ErrorKind::AlreadyExists {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            vexel_i18n::t("files.err.target_appeared"),
        )
    } else {
        e
    }
}

/// Renames `src` to `dst`. Without `replace` nothing at `dst` is ever touched. With it
/// a file replaces a file atomically; a folder in the way of a file (or the reverse) is
/// moved aside first and deleted only after the rename worked, else it is put back.
fn place(src: &Path, dst: &Path, replace: bool, job: u64) -> io::Result<()> {
    let rename_new = || crate::fs_ops::rename_dir_aware(src, dst).map_err(target_appeared);
    if !replace || fs::symlink_metadata(dst).is_err() {
        return rename_new();
    }
    let src_is_dir = fs::symlink_metadata(src)?.is_dir();
    match (src_is_dir, is_real_dir(dst)) {
        (false, false) => return fs::rename(src, dst),
        // Folders are merged by the callers, never replaced as a whole.
        (true, true) => {
            return Err(target_appeared(io::Error::from(
                io::ErrorKind::AlreadyExists,
            )))
        }
        _ => {}
    }
    let old = hidden_sibling(dst, job, "old");
    crate::fs_ops::rename_noreplace(dst, &old)?;
    if let Err(e) = rename_new() {
        if crate::fs_ops::rename_noreplace(&old, dst).is_err() {
            if let (Some(dir), Some(name)) = (dst.parent(), dst.file_name()) {
                let free = unique_dest_path(dir, &name.to_string_lossy());
                let _ = crate::fs_ops::rename_noreplace(&old, &free);
            }
        }
        return Err(e);
    }
    remove_any(&old).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", old.display())))
}

/// Temp name of a copy in progress.
fn partial_path(dst: &Path, job: u64) -> PathBuf {
    hidden_sibling(dst, job, "part")
}

/// Whether `name` is the [`partial_path`] of a program that is still running: somebody is
/// copying to it. What a crash left behind is not.
pub fn is_partial_in_use(name: &str) -> bool {
    let Some((_, ids)) = name
        .strip_prefix('.')
        .and_then(|s| s.strip_suffix(".part"))
        .and_then(|s| s.rsplit_once('.'))
    else {
        return false;
    };
    let mut fields = ids.split('-');
    let Some(pid) = fields.next().and_then(|s| u32::from_str_radix(s, 16).ok()) else {
        return false;
    };
    fields
        .next()
        .is_some_and(|s| u64::from_str_radix(s, 16).is_ok())
        && fields
            .next()
            .is_some_and(|s| u64::from_str_radix(s, 16).is_ok())
        && fields.next().is_none()
        && Path::new(&format!("/proc/{pid}")).exists()
}

/// Hidden name next to `dst`, unique per process, job and call, and never longer
/// than the 255 bytes a file name may have (the target name is shortened in it).
fn hidden_sibling(dst: &Path, job: u64, ext: &str) -> PathBuf {
    use std::sync::atomic::AtomicU64;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let suffix = format!(".{:x}-{job:x}-{n:x}.{ext}", std::process::id());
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

/// `(bytes, items)` below `path` without following symlinks; stops early (too low
/// numbers) once `cancel` is set.
pub fn measure(path: &Path, cancel: &AtomicBool) -> (u64, usize) {
    measure_below(path, cancel, 0)
}

fn measure_below(path: &Path, cancel: &AtomicBool, depth: usize) -> (u64, usize) {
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
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let (b, i) = measure_below(&e.path(), cancel, depth + 1);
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
        assert_eq!(res.first, Some(live.join("doc (Snapshot).txt")));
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

    /// Only the filesystem entry matters here. No server or permission to listen needed.
    fn socket_node(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let ret = unsafe { libc::mknod(name.as_ptr(), libc::S_IFSOCK | 0o600, 0) };
        assert_eq!(ret, 0, "{}", io::Error::last_os_error());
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
        socket_node(&sock);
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

    /// A folder on another filesystem than [`tmpdir`] (tmpfs), if there is one.
    fn other_fs(tag: &str) -> Option<PathBuf> {
        let d = Path::new("/dev/shm").join(format!("vexel-fileops-{tag}-{}", std::process::id()));
        fs::create_dir_all(&d).ok()?;
        if same_device(&d, &std::env::temp_dir()) {
            let _ = fs::remove_dir_all(&d);
            return None;
        }
        Some(d)
    }

    fn worker() -> Worker {
        Worker::new(
            1,
            Arc::new(AtomicBool::new(false)),
            mpsc::channel().0,
            mpsc::channel().1,
        )
    }

    fn mv(sources: Vec<PathBuf>, dst_dir: &Path) -> JobSpec {
        JobSpec {
            sources,
            dst_dir: dst_dir.to_path_buf(),
            is_move: true,
            dst_name: None,
        }
    }

    fn hidden_leftovers(dir: &Path) -> Vec<std::ffi::OsString> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .filter(|n| n.to_string_lossy().starts_with('.'))
            .collect()
    }

    #[test]
    fn moving_a_folder_again_that_is_already_there_keeps_it() {
        let root = tmpdir("twice");
        let (a, b) = (root.join("a"), root.join("b"));
        fs::create_dir_all(a.join("p")).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("p/f"), "only copy").unwrap();
        let replace = (ConflictChoice::Replace, false);
        let (r, _) = run(mv(vec![a.join("p")], &b), replace);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        // The source is gone now: an error, no question, and the target stays.
        let (r, asked) = run(mv(vec![a.join("p")], &b), replace);
        assert_eq!((asked, r.errors.len(), r.count), (0, 1, 0));
        assert_eq!(fs::read_to_string(b.join("p/f")).unwrap(), "only copy");
        // Even if the source vanishes after the question was answered.
        let res = worker().move_one(&a.join("p"), &b.join("p"), true);
        assert!(matches!(res, Ok(Err(_))));
        assert_eq!(fs::read_to_string(b.join("p/f")).unwrap(), "only copy");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_move_never_removes_a_target_another_job_made() {
        let root = tmpdir("parallel");
        let mut dirs = vec![root.join("same")];
        dirs.extend(other_fs("parallel"));
        let dst = root.join("dst");
        fs::create_dir_all(dst.join("dir")).unwrap();
        fs::write(dst.join("film.bin"), "first job").unwrap();
        fs::write(dst.join("dir/x"), "first job").unwrap();
        for src in &dirs {
            fs::create_dir_all(src.join("dir")).unwrap();
            fs::write(src.join("film.bin"), "second job").unwrap();
            fs::write(src.join("dir/x"), "second job").unwrap();
            for cancel in [false, true] {
                for name in ["film.bin", "dir"] {
                    // Nothing was at the target when the job looked, so replace is off.
                    let mut w = worker();
                    w.cancel.store(cancel, Ordering::SeqCst);
                    let res = w.move_one(&src.join(name), &dst.join(name), false);
                    assert!(!matches!(res, Ok(Ok(()))), "{name} cancel={cancel}");
                }
                for f in ["film.bin", "dir/x"] {
                    assert_eq!(fs::read_to_string(dst.join(f)).unwrap(), "first job");
                    assert_eq!(fs::read_to_string(src.join(f)).unwrap(), "second job");
                }
            }
        }
        assert!(hidden_leftovers(&dst).is_empty());
        for d in dirs.iter().chain([&root]) {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_failed_replace_puts_the_old_target_back() {
        let root = tmpdir("putback");
        let mut dirs = vec![root.join("same")];
        dirs.extend(other_fs("putback"));
        for src in &dirs {
            let dst = root.join("dst");
            fs::create_dir_all(src.join("d")).unwrap();
            fs::create_dir_all(dst.join("f")).unwrap();
            fs::write(src.join("d/new"), "new").unwrap();
            fs::write(src.join("f"), "new").unwrap();
            fs::write(dst.join("d"), "old").unwrap();
            fs::write(dst.join("f/old"), "old").unwrap();
            // A socket cannot be copied, so the move to another drive fails.
            socket_node(&src.join("d/s"));
            let all = (ConflictChoice::Replace, true);
            let (r, asked) = run(mv(vec![src.join("d")], &dst), all);
            assert_eq!(asked, 1);
            if src.starts_with(&root) {
                assert!(r.errors.is_empty(), "{:?}", r.errors);
                assert_eq!(fs::read_to_string(dst.join("d/new")).unwrap(), "new");
            } else {
                assert_eq!(r.errors.len(), 1);
                assert_eq!(fs::read_to_string(dst.join("d")).unwrap(), "old");
                assert_eq!(fs::read_to_string(src.join("d/new")).unwrap(), "new");
            }
            // The reverse, a file replacing a folder, works everywhere.
            let (r, _) = run(mv(vec![src.join("f")], &dst), all);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(fs::read_to_string(dst.join("f")).unwrap(), "new");
            assert!(!src.join("f").exists());
            assert!(hidden_leftovers(&dst).is_empty());
            let _ = fs::remove_dir_all(&dst);
        }
        for d in dirs.iter().chain([&root]) {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn moves_read_only_folders() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let ro = |p: &Path| fs::set_permissions(p, fs::Permissions::from_mode(0o555)).unwrap();
        let root = tmpdir("romove");
        let mut dirs = vec![root.join("same")];
        dirs.extend(other_fs("romove"));
        for src in &dirs {
            let dst = root.join("dst");
            fs::create_dir_all(src.join("ro/sub")).unwrap();
            fs::create_dir_all(&dst).unwrap();
            fs::write(src.join("ro/sub/f"), "x").unwrap();
            ro(&src.join("ro/sub"));
            ro(&src.join("ro"));
            // Over an old file of that name.
            fs::write(dst.join("ro"), "old").unwrap();
            let all = (ConflictChoice::Replace, true);
            let (r, _) = run(mv(vec![src.join("ro")], &dst), all);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert_eq!(fs::read_to_string(dst.join("ro/sub/f")).unwrap(), "x");
            assert_eq!(
                (mode(&dst.join("ro")), mode(&dst.join("ro/sub"))),
                (0o555, 0o555)
            );
            assert!(!src.join("ro").exists());

            // Merging a read-only folder into another one empties it as well.
            fs::create_dir_all(src.join("m")).unwrap();
            fs::create_dir_all(dst.join("m")).unwrap();
            fs::write(src.join("m/1"), "1").unwrap();
            ro(&src.join("m"));
            let (r, _) = run(mv(vec![src.join("m")], &dst), all);
            assert!(r.errors.is_empty(), "{:?}", r.errors);
            assert!(dst.join("m/1").exists() && !src.join("m").exists());
            let _ = crate::fs_ops::remove_dir_all_force(&dst);
        }
        for d in dirs.iter().chain([&root]) {
            let _ = crate::fs_ops::remove_dir_all_force(d);
        }
    }

    #[test]
    fn tells_running_copies_from_leftovers() {
        let name = |p: PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(is_partial_in_use(&name(partial_path(
            Path::new("/x/a.b-c.txt"),
            7
        ))));
        assert!(!is_partial_in_use(".a.txt.fffffffe-1-0.part"));
        let pid = std::process::id();
        for other in [
            "film.part",
            "a.txt",
            "part",
            "",
            "movie.1.part",
            &format!(".video.{pid:x}.part"),
            &format!("video.{pid:x}-0-0.part"),
            &format!(".video.{pid:x}-0-0-0.part"),
            &format!(".video.{pid:x}-more-0.part"),
        ] {
            assert!(!is_partial_in_use(other), "{other}");
        }
    }

    /// Runs a job and returns its last progress as well.
    fn run_progress(spec: JobSpec) -> (JobResult, Progress) {
        let (tx, rx) = mpsc::channel();
        let _handle = spawn_job(1, spec, "x".into(), tx);
        let mut last = Progress::default();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("job hung") {
                JobEvent::Progress { progress, .. } => last = progress,
                JobEvent::Conflict(_) => panic!("unexpected question"),
                JobEvent::Done(r) => return (r, last),
            }
        }
    }

    #[test]
    fn a_move_on_the_same_drive_does_not_walk_the_folder() {
        let root = tmpdir("nowalk");
        fs::create_dir_all(root.join("a/tree/sub")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        for n in 0..5 {
            fs::write(root.join(format!("a/tree/sub/{n}")), "x").unwrap();
        }
        let (r, p) = run_progress(mv(vec![root.join("a/tree")], &root.join("b")));
        assert_eq!((r.count, r.errors.len()), (1, 0));
        assert_eq!((p.done_items, p.total_items, p.total_bytes), (1, 1, 0));
        assert!(root.join("b/tree/sub/4").exists());
        // Measuring stops once the job is cancelled.
        let (_, items) = measure(&root, &AtomicBool::new(true));
        assert_eq!(items, 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_move_to_another_drive_deletes_the_sources_at_the_end() {
        let Some(src) = other_fs("batch") else { return };
        let root = tmpdir("batch");
        fs::create_dir_all(src.join("tree/sub")).unwrap();
        fs::create_dir_all(root.join("tree")).unwrap();
        fs::write(src.join("tree/sub/x"), "x").unwrap();
        fs::write(src.join("tree/y"), "yy").unwrap();
        fs::write(src.join("f"), "fff").unwrap();

        // Copied, but not deleted before the drive has written it out.
        let mut w = worker();
        let res = w.move_one(&src.join("f"), &root.join("f"), false);
        assert!(matches!(res, Ok(Ok(()))));
        assert!(src.join("f").exists() && root.join("f").exists());
        assert_eq!(w.unsynced.len(), 1);
        assert_eq!(w.unsynced[0].0, root);
        // The drive reports an error: the source stays.
        let no_sync = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(&root)
            .unwrap();
        w.unsynced = vec![(root.clone(), Some(no_sync))];
        let (left, errors) = w.finish();
        assert_eq!((left, errors.len()), (vec![src.join("f")], 1));
        assert!(src.join("f").exists());
        fs::remove_file(root.join("f")).unwrap();

        // A whole job, merging into a folder that is there.
        let spec = mv(vec![src.join("tree"), src.join("f")], &root);
        let (r, asked) = run(spec, (ConflictChoice::Replace, true));
        assert_eq!((asked, r.count), (1, 2));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read_to_string(root.join("tree/sub/x")).unwrap(), "x");
        assert_eq!(fs::read_to_string(root.join("f")).unwrap(), "fff");
        assert_eq!(fs::read_dir(&src).unwrap().count(), 0);
        for d in [&src, &root] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_move_keeps_sources_that_changed_after_they_were_copied() {
        let Some(src) = other_fs("changed") else {
            return;
        };
        let root = tmpdir("changed");
        fs::create_dir_all(src.join("tree/sub")).unwrap();
        for f in ["doc", "same", "tree/sub/a"] {
            fs::write(src.join(f), "old").unwrap();
        }
        let mut w = worker();
        for n in ["doc", "same", "tree"] {
            let res = w.move_one(&src.join(n), &root.join(n), false);
            assert!(matches!(res, Ok(Ok(()))));
        }
        // The job goes on with other files while someone keeps working.
        fs::write(src.join("doc"), "newer text").unwrap();
        fs::write(src.join("tree/sub/b"), "added").unwrap();
        let (left, errors) = w.finish();
        assert_eq!(left, [src.join("doc"), src.join("tree")]);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(fs::read_to_string(src.join("doc")).unwrap(), "newer text");
        assert_eq!(fs::read_to_string(src.join("tree/sub/b")).unwrap(), "added");
        assert!(!src.join("same").exists());

        // A folder and something in it, both chosen (search hits), go together.
        fs::remove_dir_all(root.join("tree")).unwrap();
        let spec = mv(vec![src.join("tree/sub/a"), src.join("tree")], &root);
        let (r, _) = run(spec, (ConflictChoice::Cancel, false));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(!src.join("tree").exists() && root.join("tree/sub/b").exists());
        for d in [&src, &root] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn move_keeps_the_source_when_its_destination_is_replaced_or_removed() {
        let Some(src) = other_fs("changed-dest") else {
            return;
        };
        let dst = tmpdir("changed-dest");
        fs::create_dir_all(src.join("tree")).unwrap();
        let mut w = worker();
        for n in ["gone", "replaced", "tree/file", "modified"] {
            fs::write(src.join(n), "one").unwrap();
        }
        for n in ["gone", "replaced", "tree", "modified"] {
            w.move_one(&src.join(n), &dst.join(n), false)
                .unwrap()
                .unwrap();
        }
        // While the rest of the job is in progress:
        fs::remove_file(dst.join("gone")).unwrap();
        fs::write(dst.join("other"), "two").unwrap();
        fs::rename(dst.join("other"), dst.join("replaced")).unwrap();
        fs::remove_file(dst.join("tree/file")).unwrap();
        let path = src.join("modified");
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(src.join("new"), "two").unwrap();
        File::open(src.join("new"))
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        fs::rename(src.join("new"), path).unwrap();
        let (left, errors) = w.finish();
        assert_eq!((left.len(), errors.len()), (4, 4), "{errors:?}");
        for n in ["gone", "replaced", "tree/file"] {
            assert_eq!(fs::read_to_string(src.join(n)).unwrap(), "one");
        }
        assert_eq!(fs::read_to_string(src.join("modified")).unwrap(), "two");
        assert_eq!(fs::read_to_string(dst.join("replaced")).unwrap(), "two");
        for d in [&src, &dst] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn moving_two_links_of_one_file_does_not_count_as_an_edit() {
        let Some(src) = other_fs("hardlinks") else {
            return;
        };
        let dst = tmpdir("hardlinks");
        fs::write(src.join("a"), "shared").unwrap();
        fs::hard_link(src.join("a"), src.join("b")).unwrap();
        let spec = mv(vec![src.join("a"), src.join("b")], &dst);
        let (r, _) = run(spec, (ConflictChoice::Cancel, false));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(fs::read_dir(&src).unwrap().count(), 0);
        for n in ["a", "b"] {
            assert_eq!(fs::read_to_string(dst.join(n)).unwrap(), "shared");
        }
        for d in [&src, &dst] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn moves_into_a_folder_that_cannot_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let Some(src) = other_fs("dropbox") else {
            return;
        };
        let root = tmpdir("dropbox");
        fs::write(src.join("f"), "x").unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o300)).unwrap();
        let (r, _) = run(
            mv(vec![src.join("f")], &root),
            (ConflictChoice::Skip, false),
        );
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(root.join("f").exists() && !src.join("f").exists());
        for d in [&src, &root] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn stopping_jobs_leaves_no_half_files() {
        let Some(src) = other_fs("stop") else { return };
        let root = tmpdir("stop");
        fs::create_dir_all(src.join("d")).unwrap();
        // Far more than is copied before the cancel (sparse, so it costs nothing).
        let big = File::create(src.join("d/big")).unwrap();
        big.set_len(200 << 30).unwrap();
        let (tx, rx) = mpsc::channel();
        let spec = mv(vec![src.join("d")], &root);
        let mut jobs = vec![spawn_job(7, spec, "x".into(), tx)];
        while hidden_leftovers(&root).is_empty() {
            std::thread::sleep(Duration::from_millis(1));
        }
        stop_jobs(&mut jobs, &rx, Duration::from_secs(20));
        assert!(jobs.is_empty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        assert!(src.join("d/big").exists());
        for d in [&src, &root] {
            let _ = fs::remove_dir_all(d);
        }
    }
}
