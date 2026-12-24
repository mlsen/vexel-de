use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    pub label: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
}

impl VolumeInfo {
    pub fn used_ratio(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiskNode {
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub item_count: u64,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct DiskTree {
    pub root_path: PathBuf,
    pub nodes: Vec<DiskNode>,
    pub scan_duration_ms: u64,
    #[allow(dead_code)]
    pub skipped_errors: u64,
}

impl DiskTree {
    #[cfg(test)]
    pub fn total_bytes(&self) -> u64 {
        self.nodes.first().map(|n| n.size_bytes).unwrap_or(0)
    }

    pub fn node(&self, id: usize) -> Option<&DiskNode> {
        self.nodes.get(id)
    }

    /// Reconstructs the full filesystem path for `node_id`. `None` for entries that are no
    /// longer in the tree because they, or a folder above them, were removed.
    pub fn full_path(&self, node_id: usize) -> Option<PathBuf> {
        let mut parts: Vec<&str> = Vec::new();
        let mut cur = node_id;
        while cur != 0 {
            let node = self.nodes.get(cur)?;
            parts.push(&node.name);
            cur = node.parent?;
        }
        let mut path = self.root_path.clone();
        path.extend(parts.into_iter().rev());
        Some(path)
    }

    /// The entry at `path`, if it is part of the tree. The root itself does not count.
    pub fn find_path(&self, path: &Path) -> Option<usize> {
        let mut cur = 0;
        for seg in path.strip_prefix(&self.root_path).ok()?.components() {
            let children = &self.nodes.get(cur)?.children;
            cur = *children
                .iter()
                .find(|&&c| seg.as_os_str() == self.nodes[c].name.as_str())?;
        }
        (cur != 0).then_some(cur)
    }

    /// Whether `node_id` is `folder` or lies somewhere below it.
    pub fn is_within(&self, node_id: usize, folder: usize) -> bool {
        self.ancestors(node_id).contains(&folder)
    }

    /// Returns the chain of node IDs from root (0) down to `node_id` inclusive.
    pub fn ancestors(&self, node_id: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut cur = Some(node_id);
        while let Some(id) = cur {
            if let Some(node) = self.nodes.get(id) {
                chain.push(id);
                cur = node.parent;
            } else {
                break;
            }
        }
        chain.reverse();
        chain
    }

    /// [`remove_node`](Self::remove_node) for a view that shows the folder `current` with the
    /// entry `selected`: a view inside the removed folder moves to the folder above it, and
    /// when the selected entry goes, its neighbour is selected. Anything else stays put.
    pub fn remove_and_follow(
        &mut self,
        node_id: usize,
        current: &mut usize,
        selected: &mut Option<usize>,
    ) -> bool {
        let Some(parent) = self.nodes.get(node_id).and_then(|n| n.parent) else {
            return false;
        };
        let pos = self.nodes[parent]
            .children
            .iter()
            .position(|&c| c == node_id)
            .unwrap_or(0);
        if self.is_within(*current, node_id) {
            *current = parent;
        }
        let selection_gone = selected.is_some_and(|sel| self.is_within(sel, node_id));
        if !self.remove_node(node_id) {
            return false;
        }
        if selection_gone {
            // The selected entry can lie below the open folder (sunburst rings).
            let siblings = &self.nodes[*current].children;
            let pos = if *current == parent { pos } else { 0 };
            *selected = siblings.get(pos).or(siblings.last()).copied();
        }
        true
    }

    /// Removes `node_id` from its parent's children list and subtracts its bytes/items
    /// up the ancestor chain so the UI updates instantly after deletion or trashing.
    pub fn remove_node(&mut self, node_id: usize) -> bool {
        if node_id == 0 || node_id >= self.nodes.len() {
            return false;
        }
        let Some(parent_id) = self.nodes[node_id].parent else {
            return false;
        };
        let freed_bytes = self.nodes[node_id].size_bytes;
        let freed_items = if self.nodes[node_id].is_dir {
            self.nodes[node_id].item_count.saturating_add(1)
        } else {
            self.nodes[node_id].item_count.max(1)
        };

        if let Some(parent) = self.nodes.get_mut(parent_id) {
            parent.children.retain(|&c| c != node_id);
        }
        self.nodes[node_id].parent = None;
        self.nodes[node_id].size_bytes = 0;
        self.nodes[node_id].children.clear();

        let mut cur = Some(parent_id);
        while let Some(id) = cur {
            if let Some(n) = self.nodes.get_mut(id) {
                n.size_bytes = n.size_bytes.saturating_sub(freed_bytes);
                n.item_count = n.item_count.saturating_sub(freed_items);
                cur = n.parent;
            } else {
                break;
            }
        }
        // Re-sort affected ancestor child lists descending by size
        let mut cur = Some(parent_id);
        while let Some(id) = cur {
            let next_p = self.nodes.get(id).and_then(|n| n.parent);
            if let Some(p_id) = next_p {
                let mut kids = std::mem::take(&mut self.nodes[p_id].children);
                kids.sort_by(|&a, &b| self.nodes[b].size_bytes.cmp(&self.nodes[a].size_bytes));
                self.nodes[p_id].children = kids;
            }
            cur = next_p;
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupKind {
    Trash,
    UserCache,
    Thumbnails,
    BrowserCaches,
    CargoCache,
    NixStore,
    JournalLogs,
}

impl CleanupKind {
    pub const ALL: &'static [CleanupKind] = &[
        CleanupKind::Trash,
        CleanupKind::NixStore,
        CleanupKind::UserCache,
        CleanupKind::BrowserCaches,
        CleanupKind::CargoCache,
        CleanupKind::Thumbnails,
        CleanupKind::JournalLogs,
    ];

    pub fn needs_root(self) -> bool {
        matches!(self, CleanupKind::NixStore | CleanupKind::JournalLogs)
    }

    pub fn title_key(self) -> &'static str {
        match self {
            CleanupKind::Trash => "disk.clean.trash_title",
            CleanupKind::UserCache => "disk.clean.cache_title",
            CleanupKind::Thumbnails => "disk.clean.thumbs_title",
            CleanupKind::BrowserCaches => "disk.clean.browser_title",
            CleanupKind::CargoCache => "disk.clean.cargo_title",
            CleanupKind::NixStore => "disk.clean.nix_title",
            CleanupKind::JournalLogs => "disk.clean.journal_title",
        }
    }

    pub fn desc_key(self) -> &'static str {
        match self {
            CleanupKind::Trash => "disk.clean.trash_desc",
            CleanupKind::UserCache => "disk.clean.cache_desc",
            CleanupKind::Thumbnails => "disk.clean.thumbs_desc",
            CleanupKind::BrowserCaches => "disk.clean.browser_desc",
            CleanupKind::CargoCache => "disk.clean.cargo_desc",
            CleanupKind::NixStore => "disk.clean.nix_desc",
            CleanupKind::JournalLogs => "disk.clean.journal_desc",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CleanupEntry {
    pub kind: CleanupKind,
    pub size_bytes: u64,
    pub detail: String,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub struct HomeSnapshot {
    pub id: u64,
    pub date: String,
    pub description: String,
    pub cleanup: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub enum WorkerCmd {
    ScanCleanup,
    RunCleanup(CleanupKind),
    ListSnapshots,
    CreateSnapshot(String),
    DeleteSnapshot(u64),
    /// Move the scanned entry at `path` to the trash, or delete it for good.
    RemovePath {
        path: PathBuf,
        permanent: bool,
    },
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    VolumesLoaded(Vec<VolumeInfo>),
    ScanProgress {
        path: PathBuf,
        bytes: u64,
        files: u64,
        dirs: u64,
    },
    ScanFinished(DiskTree),
    CleanupLoaded(Vec<CleanupEntry>),
    CleanupFinished {
        ok: bool,
        message: String,
    },
    SnapshotsLoaded(Result<Vec<HomeSnapshot>, String>),
    SnapshotOpFinished {
        ok: bool,
        message: String,
    },
    PathRemoved {
        path: PathBuf,
        permanent: bool,
        result: Result<(), String>,
    },
}

/// Tells a running scan that a newer one was requested: every `scan_path` call bumps the
/// shared generation, and a scan stops as soon as it is no longer the newest.
pub struct ScanToken {
    current: Arc<AtomicU64>,
    mine: u64,
}

impl ScanToken {
    fn cancelled(&self) -> bool {
        self.current.load(Ordering::Relaxed) != self.mine
    }

    #[cfg(test)]
    pub fn never() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(0)),
            mine: 0,
        }
    }
}

/// Two background threads: one only scans directory trees, the other runs everything else
/// (volume list, cleanup, snapshots, trash/delete). A long scan therefore never holds up the
/// Cleanup and Snapshots tabs, and measuring `/nix/store` never holds up a scan.
pub struct DiskWorker {
    cmd_tx: Sender<WorkerCmd>,
    scan_tx: Sender<(PathBuf, u64)>,
    evt_rx: Receiver<WorkerEvent>,
    scan_gen: Arc<AtomicU64>,
    wake_rx: Option<UnixStream>,
}

fn wake_ui(wake_tx: &Option<UnixStream>) {
    if let Some(mut s) = wake_tx.as_ref() {
        // Non-blocking: a full socket buffer means the UI has wakeups pending anyway.
        let _ = s.write_all(b"!");
    }
}

fn send_evt(evt_tx: &Sender<WorkerEvent>, wake_tx: &Option<UnixStream>, ev: WorkerEvent) {
    let _ = evt_tx.send(ev);
    wake_ui(wake_tx);
}

fn scan_loop(
    scan_rx: Receiver<(PathBuf, u64)>,
    scan_gen: Arc<AtomicU64>,
    evt_tx: Sender<WorkerEvent>,
    wake_tx: Arc<Option<UnixStream>>,
) {
    while let Ok((mut path, mut gen)) = scan_rx.recv() {
        // Only the newest request matters.
        while let Ok((newer_path, newer_gen)) = scan_rx.try_recv() {
            path = newer_path;
            gen = newer_gen;
        }
        let token = ScanToken {
            current: scan_gen.clone(),
            mine: gen,
        };
        if token.cancelled() {
            continue;
        }
        let tree = scan_directory_tree(&path, &token, &evt_tx, &wake_tx);
        if !token.cancelled() {
            send_evt(&evt_tx, &wake_tx, WorkerEvent::ScanFinished(tree));
        }
    }
}

fn run_op(cmd: WorkerCmd, evt_tx: &Sender<WorkerEvent>, wake_tx: &Option<UnixStream>) {
    let send = |ev| send_evt(evt_tx, wake_tx, ev);
    match cmd {
        WorkerCmd::ScanCleanup => {
            send(WorkerEvent::CleanupLoaded(scan_cleanup_targets()));
        }
        WorkerCmd::RunCleanup(kind) => {
            let (ok, message) = match execute_cleanup(kind) {
                Ok(msg) => (true, msg),
                Err(err) => (false, err),
            };
            send(WorkerEvent::CleanupFinished { ok, message });
            send(WorkerEvent::CleanupLoaded(scan_cleanup_targets()));
            send(WorkerEvent::VolumesLoaded(list_mounted_volumes()));
        }
        WorkerCmd::ListSnapshots => {
            send(WorkerEvent::SnapshotsLoaded(list_home_snapshots()));
        }
        WorkerCmd::CreateSnapshot(desc) => {
            let (ok, message) = match create_home_snapshot(&desc) {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            };
            send(WorkerEvent::SnapshotOpFinished { ok, message });
            send(WorkerEvent::SnapshotsLoaded(list_home_snapshots()));
        }
        WorkerCmd::DeleteSnapshot(id) => {
            let (ok, message) = match delete_home_snapshot(id) {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            };
            send(WorkerEvent::SnapshotOpFinished { ok, message });
            send(WorkerEvent::SnapshotsLoaded(list_home_snapshots()));
        }
        WorkerCmd::RemovePath { path, permanent } => {
            let result = if permanent {
                delete_permanently(&path)
            } else {
                move_to_trash(&path)
            };
            send(WorkerEvent::PathRemoved {
                path,
                permanent,
                result,
            });
            send(WorkerEvent::VolumesLoaded(list_mounted_volumes()));
        }
    }
}

impl DiskWorker {
    pub fn spawn(initial_path: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (scan_tx, scan_rx) = mpsc::channel::<(PathBuf, u64)>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();
        let scan_gen = Arc::new(AtomicU64::new(0));

        let (wake_rx, wake_tx) = match UnixStream::pair() {
            Ok((r, w)) => {
                let _ = r.set_nonblocking(true);
                let _ = w.set_nonblocking(true);
                (Some(r), Arc::new(Some(w)))
            }
            Err(_) => (None, Arc::new(None)),
        };

        let _ = scan_tx.send((initial_path, 0));
        {
            let scan_gen = scan_gen.clone();
            let evt_tx = evt_tx.clone();
            let wake_tx = wake_tx.clone();
            let _ = thread::Builder::new()
                .name("vexel-disk-scan".into())
                .spawn(move || scan_loop(scan_rx, scan_gen, evt_tx, wake_tx));
        }
        let _ = thread::Builder::new()
            .name("vexel-disk-ops".into())
            .spawn(move || {
                send_evt(
                    &evt_tx,
                    &wake_tx,
                    WorkerEvent::VolumesLoaded(list_mounted_volumes()),
                );
                while let Ok(cmd) = cmd_rx.recv() {
                    run_op(cmd, &evt_tx, &wake_tx);
                }
            });

        Self {
            cmd_tx,
            scan_tx,
            evt_rx,
            scan_gen,
            wake_rx,
        }
    }

    /// Scans `path`, abandoning any scan still running or queued.
    pub fn scan_path(&self, path: PathBuf) {
        let gen = self.scan_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.scan_tx.send((path, gen));
    }

    pub fn send(&self, cmd: WorkerCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn wake_fd(&self) -> Option<RawFd> {
        self.wake_rx.as_ref().map(|s| s.as_raw_fd())
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        if let Some(ref s) = self.wake_rx {
            let mut buf = [0u8; 64];
            let mut r = s;
            while std::io::Read::read(&mut r, &mut buf).is_ok_and(|n| n > 0) {}
        }
        let mut out = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn statvfs_space(path: &Path) -> Option<(u64, u64, u64)> {
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    let total = stat.f_blocks.saturating_mul(frsize);
    let free = stat.f_bfree.saturating_mul(frsize);
    let avail = stat.f_bavail.saturating_mul(frsize);
    let used = total.saturating_sub(free);
    Some((total, used, avail))
}

fn unescape_mount_path(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn list_mounted_volumes() -> Vec<VolumeInfo> {
    let Ok(raw) = fs::read_to_string("/proc/mounts") else {
        return Vec::new();
    };
    let ignored_fs = [
        "proc",
        "sysfs",
        "tmpfs",
        "devtmpfs",
        "devpts",
        "cgroup",
        "cgroup2",
        "securityfs",
        "debugfs",
        "tracefs",
        "pstore",
        "efivarfs",
        "autofs",
        "mqueue",
        "hugetlbfs",
        "configfs",
        "fusectl",
        "overlay",
        "squashfs",
        "nsfs",
        "ramfs",
        "rpc_pipefs",
        "fuse.portal",
        "fuse.gvfsd-fuse",
    ];

    let mut seen_mounts: HashSet<PathBuf> = HashSet::new();
    let mut seen_devs: HashSet<(String, u64)> = HashSet::new();
    let mut out = Vec::new();

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(dev) = parts.next() else { continue };
        let Some(mp_raw) = parts.next() else { continue };
        let Some(fs_type) = parts.next() else {
            continue;
        };

        if ignored_fs.contains(&fs_type) || !dev.starts_with('/') {
            continue;
        }
        let mp = PathBuf::from(unescape_mount_path(mp_raw));
        if mp.starts_with("/nix/store")
            || mp.starts_with("/run/credentials")
            || mp.starts_with("/snap")
        {
            continue;
        }
        if !seen_mounts.insert(mp.clone()) {
            continue;
        }
        let Some((total_bytes, used_bytes, avail_bytes)) = statvfs_space(&mp) else {
            continue;
        };
        if total_bytes < 16 * 1024 * 1024 {
            continue;
        }
        // Deduplicate Btrfs subvolume bind mounts sharing the exact same backing device & total size
        // while always keeping `/` and `/home` and `/boot`!
        let keep_special =
            mp == Path::new("/") || mp == Path::new("/home") || mp == Path::new("/boot");
        if !keep_special && !seen_devs.insert((dev.to_string(), total_bytes)) {
            continue;
        } else {
            seen_devs.insert((dev.to_string(), total_bytes));
        }

        let label = if mp == Path::new("/") {
            vexel_i18n::t("disk.vol_root")
        } else if mp == Path::new("/home") {
            vexel_i18n::t("disk.vol_home")
        } else if mp == Path::new("/boot") {
            "Boot".to_string()
        } else {
            mp.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(mp_raw)
                .to_string()
        };

        out.push(VolumeInfo {
            label,
            mount_point: mp,
            fs_type: fs_type.to_string(),
            total_bytes,
            used_bytes,
            avail_bytes,
        });
    }

    out.sort_by(|a, b| {
        let rank = |p: &Path| {
            if p == Path::new("/") {
                0
            } else if p == Path::new("/home") {
                1
            } else if p == Path::new("/boot") {
                2
            } else {
                3
            }
        };
        rank(&a.mount_point)
            .cmp(&rank(&b.mount_point))
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    out
}

/// Intermediate owned tree built per worker thread before merging into the compact arena.
struct TempNode {
    name: String,
    is_dir: bool,
    size_bytes: u64,
    item_count: u64,
    children: Vec<TempNode>,
}

const FUSE_SUPER_MAGIC: i64 = 0x6573_5546;

/// Whether `st_blocks` says how much space a file takes on the filesystem holding `path`.
/// Kernel filesystems always fill it in; FUSE ones may leave it at 0 for every file.
fn fs_reports_blocks(path: &Path) -> bool {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: `cpath` is a valid C string and `stat` a writable statfs buffer.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(cpath.as_ptr(), &mut stat) } != 0 {
        return true;
    }
    stat.f_type as i64 != FUSE_SUPER_MAGIC
}

/// Space a file takes on disk. A file without allocated blocks (a sparse image that was only
/// `truncate`d, a preallocated download) takes none, however large it claims to be; its
/// length only counts where the filesystem does not report blocks at all.
fn allocated_bytes(meta: &fs::Metadata, fs_reports_blocks: bool) -> u64 {
    let blocks = meta.blocks().saturating_mul(512);
    if blocks > 0 || fs_reports_blocks {
        blocks
    } else {
        meta.len()
    }
}

struct ScanCounters {
    bytes: AtomicU64,
    files: AtomicU64,
    dirs: AtomicU64,
    errors: AtomicU64,
    seen_inodes: Mutex<HashSet<(u64, u64)>>,
    fs_reports_blocks: bool,
}

impl ScanCounters {
    fn new(fs_reports_blocks: bool) -> Self {
        Self {
            bytes: AtomicU64::new(0),
            files: AtomicU64::new(0),
            dirs: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            seen_inodes: Mutex::new(HashSet::with_capacity(4096)),
            fs_reports_blocks,
        }
    }

    fn count_file_bytes(&self, meta: &fs::Metadata) -> u64 {
        let size = allocated_bytes(meta, self.fs_reports_blocks);
        if meta.nlink() > 1 {
            if let Ok(mut set) = self.seen_inodes.lock() {
                if !set.insert((meta.dev(), meta.ino())) {
                    return 0;
                }
            }
        }
        size
    }
}

const MAX_SCAN_DEPTH: u32 = 256;

fn scan_subtree_recursive(
    path: &Path,
    root_dev: u64,
    cancel: &ScanToken,
    counters: &ScanCounters,
    depth: u32,
) -> TempNode {
    // Lossy like the file names below, never the whole path: a node name is one path segment.
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    if cancel.cancelled() || depth >= MAX_SCAN_DEPTH {
        return TempNode {
            name,
            is_dir: true,
            size_bytes: 0,
            item_count: 0,
            children: Vec::new(),
        };
    }

    counters.dirs.fetch_add(1, Ordering::Relaxed);
    let mut children = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_items = 0u64;

    let read_dir = match fs::read_dir(path) {
        Ok(rd) => rd,
        Err(_) => {
            counters.errors.fetch_add(1, Ordering::Relaxed);
            return TempNode {
                name,
                is_dir: true,
                size_bytes: 0,
                item_count: 0,
                children,
            };
        }
    };

    for entry in read_dir {
        if cancel.cancelled() {
            break;
        }
        let Ok(entry) = entry else {
            counters.errors.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            counters.errors.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        if meta.dev() != root_dev {
            continue;
        }
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let child_path = entry.path();
            let sub = scan_subtree_recursive(&child_path, root_dev, cancel, counters, depth + 1);
            total_bytes = total_bytes.saturating_add(sub.size_bytes);
            total_items = total_items.saturating_add(sub.item_count).saturating_add(1);
            children.push(sub);
        } else if ft.is_file() {
            let sz = counters.count_file_bytes(&meta);
            counters.bytes.fetch_add(sz, Ordering::Relaxed);
            counters.files.fetch_add(1, Ordering::Relaxed);
            total_bytes = total_bytes.saturating_add(sz);
            total_items = total_items.saturating_add(1);
            children.push(TempNode {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir: false,
                size_bytes: sz,
                item_count: 1,
                children: Vec::new(),
            });
        }
    }

    children.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));
    TempNode {
        name,
        is_dir: true,
        size_bytes: total_bytes,
        item_count: total_items,
        children,
    }
}

fn flatten_temp_node(temp: TempNode, parent: Option<usize>, arena: &mut Vec<DiskNode>) -> usize {
    let id = arena.len();
    let child_count = temp.children.len();
    arena.push(DiskNode {
        name: temp.name,
        is_dir: temp.is_dir,
        size_bytes: temp.size_bytes,
        item_count: temp.item_count,
        parent,
        children: Vec::new(),
    });
    let mut child_ids = Vec::with_capacity(child_count);
    for child in temp.children {
        let cid = flatten_temp_node(child, Some(id), arena);
        child_ids.push(cid);
    }
    arena[id].children = child_ids;
    id
}

/// Scans `root_path` in parallel (bounded thread pool across top-level subdirectories),
/// respecting filesystem boundaries and deduplicating hardlinks.
pub fn scan_directory_tree(
    root_path: &Path,
    cancel: &ScanToken,
    evt_tx: &Sender<WorkerEvent>,
    wake_tx: &Option<UnixStream>,
) -> DiskTree {
    let started = Instant::now();
    let root_name = root_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| root_path.display().to_string());

    let Ok(root_meta) = fs::metadata(root_path) else {
        return DiskTree {
            root_path: root_path.to_path_buf(),
            nodes: vec![DiskNode {
                name: root_name,
                is_dir: true,
                size_bytes: 0,
                item_count: 0,
                parent: None,
                children: Vec::new(),
            }],
            scan_duration_ms: started.elapsed().as_millis() as u64,
            skipped_errors: 1,
        };
    };
    let root_dev = root_meta.dev();
    let counters = ScanCounters::new(fs_reports_blocks(root_path));

    // Collect top-level entries to fan out subdirectories across worker threads
    let mut top_dirs: Vec<PathBuf> = Vec::new();
    let mut top_files: Vec<TempNode> = Vec::new();

    if let Ok(rd) = fs::read_dir(root_path) {
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                counters.errors.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if meta.dev() != root_dev {
                continue;
            }
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                top_dirs.push(p);
            } else if ft.is_file() {
                let sz = counters.count_file_bytes(&meta);
                counters.bytes.fetch_add(sz, Ordering::Relaxed);
                counters.files.fetch_add(1, Ordering::Relaxed);
                top_files.push(TempNode {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    is_dir: false,
                    size_bytes: sz,
                    item_count: 1,
                    children: Vec::new(),
                });
            }
        }
    } else {
        counters.errors.fetch_add(1, Ordering::Relaxed);
    }

    let queue = Mutex::new(top_dirs);
    let results: Mutex<Vec<TempNode>> = Mutex::new(Vec::new());
    let worker_count = thread::available_parallelism()
        .map(|n| n.get().clamp(2, 6))
        .unwrap_or(4);
    let done = AtomicBool::new(false);
    let prog_tx = evt_tx.clone();

    thread::scope(|s| {
        // Progress reporter while the workers scan. It parks instead of sleeping so the end of
        // the scan wakes it at once: a small folder must not wait out a 90 ms nap.
        let progress = s.spawn(|| {
            let prog_tx = prog_tx;
            loop {
                thread::park_timeout(Duration::from_millis(90));
                if done.load(Ordering::Relaxed) {
                    break;
                }
                send_evt(
                    &prog_tx,
                    wake_tx,
                    WorkerEvent::ScanProgress {
                        path: root_path.to_path_buf(),
                        bytes: counters.bytes.load(Ordering::Relaxed),
                        files: counters.files.load(Ordering::Relaxed),
                        dirs: counters.dirs.load(Ordering::Relaxed),
                    },
                );
            }
        });

        let workers: Vec<_> = (0..worker_count)
            .map(|_| {
                s.spawn(|| loop {
                    if cancel.cancelled() {
                        break;
                    }
                    let next = queue.lock().ok().and_then(|mut v| v.pop());
                    let Some(dir) = next else { break };
                    let sub = scan_subtree_recursive(&dir, root_dev, cancel, &counters, 1);
                    if let Ok(mut out) = results.lock() {
                        out.push(sub);
                    }
                })
            })
            .collect();
        for worker in workers {
            let _ = worker.join();
        }
        done.store(true, Ordering::Relaxed);
        progress.thread().unpark();
    });

    let mut all_children = results.into_inner().unwrap_or_default();
    all_children.extend(top_files);
    all_children.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));

    let total_bytes: u64 = all_children
        .iter()
        .fold(0u64, |acc, c| acc.saturating_add(c.size_bytes));
    let total_items: u64 = all_children.iter().fold(0u64, |acc, c| {
        let add = if c.is_dir {
            c.item_count.saturating_add(1)
        } else {
            c.item_count
        };
        acc.saturating_add(add)
    });

    let root_temp = TempNode {
        name: root_name,
        is_dir: true,
        size_bytes: total_bytes,
        item_count: total_items,
        children: all_children,
    };

    let mut arena = Vec::with_capacity(1024);
    flatten_temp_node(root_temp, None, &mut arena);

    DiskTree {
        root_path: root_path.to_path_buf(),
        nodes: arena,
        scan_duration_ms: started.elapsed().as_millis() as u64,
        skipped_errors: counters.errors.load(Ordering::Relaxed),
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

/// Returns true if deleting `path` is refused for safety (system root or critical top-level dirs).
pub fn is_protected_path(path: &Path) -> bool {
    let protected = [
        "/",
        "/bin",
        "/boot",
        "/dev",
        "/etc",
        "/home",
        "/lib",
        "/lib64",
        "/nix",
        "/nix/store",
        "/proc",
        "/root",
        "/run",
        "/sbin",
        "/sys",
        "/usr",
        "/var",
    ];
    let check_one = |candidate: &Path| -> bool {
        if protected.iter().any(|p| candidate == Path::new(p)) {
            return true;
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() && candidate == Path::new(&home) {
                return true;
            }
        }
        false
    };
    let lex = normalize_lexical(path);
    if check_one(path) || check_one(&lex) {
        return true;
    }
    if let Ok(canon) = fs::canonicalize(path) {
        if check_one(&canon) {
            return true;
        }
    }
    false
}

fn trash_percent_encode(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn format_trash_deletion_date() -> String {
    let mut now: libc::time_t = 0;
    unsafe { libc::time(&mut now) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if ok {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    } else {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{ts}")
    }
}

fn user_trash_root() -> Result<PathBuf, String> {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed).join("Trash"));
        }
    }
    let home = std::env::var("HOME").map_err(|_| "HOME not set".to_string())?;
    Ok(PathBuf::from(home).join(".local/share/Trash"))
}

/// Moves a file or directory to the user's Freedesktop Trash (`$XDG_DATA_HOME/Trash` or `~/.local/share/Trash`).
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    if is_protected_path(path) {
        return Err(vexel_i18n::t("disk.err.protected_path"));
    }
    let trash_root = user_trash_root()?;
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    fs::create_dir_all(&files_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&info_dir).map_err(|e| e.to_string())?;

    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("item");
    let mut candidate = base_name.to_string();
    let mut suffix = 1u32;
    while fs::symlink_metadata(files_dir.join(&candidate)).is_ok()
        || fs::symlink_metadata(info_dir.join(format!("{candidate}.trashinfo"))).is_ok()
    {
        candidate = format!("{base_name}.{suffix}");
        suffix += 1;
    }

    let dst = files_dir.join(&candidate);
    let info_path = info_dir.join(format!("{candidate}.trashinfo"));
    let trashinfo = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        trash_percent_encode(path),
        format_trash_deletion_date()
    );
    fs::write(&info_path, trashinfo).map_err(|e| e.to_string())?;

    if let Err(err) = fs::rename(path, &dst) {
        // Cross-device rename fails with EXDEV; fall back to `mv`
        let ok = Command::new("mv")
            .arg("--")
            .arg(path)
            .arg(&dst)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            let _ = fs::remove_file(&info_path);
            return Err(err.to_string());
        }
    }
    Ok(())
}

/// Permanently removes a file or directory (guarded against critical system paths).
pub fn delete_permanently(path: &Path) -> Result<(), String> {
    if is_protected_path(path) {
        return Err(vexel_i18n::t("disk.err.protected_path"));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}

pub fn open_in_files(path: &Path) {
    let dir = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let _ = Command::new("vexel-files")
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

pub fn open_in_terminal(path: &Path) {
    let dir = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let _ = Command::new("vexel-term")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn dir_size_fast(path: &Path) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    let dev = meta.dev();
    let reports_blocks = fs_reports_blocks(path);
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else { continue };
        for entry in rd.flatten() {
            let Ok(m) = entry.metadata() else {
                continue;
            };
            if m.dev() != dev || m.file_type().is_symlink() {
                continue;
            }
            if m.file_type().is_dir() {
                stack.push(entry.path());
            } else if m.file_type().is_file() {
                total = total.saturating_add(allocated_bytes(&m, reports_blocks));
            }
        }
    }
    total
}

fn user_home() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from)
}

fn count_nixos_generations() -> usize {
    let Ok(rd) = fs::read_dir("/nix/var/nix/profiles") else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            s.starts_with("system-") && s.ends_with("-link")
        })
        .count()
}

fn du_bytes_quick(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    if let Ok(out) = Command::new("du")
        .args(["-sbx", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            if let Some(first) = String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
            {
                return first;
            }
        }
    }
    dir_size_fast(path)
}

pub fn scan_cleanup_targets() -> Vec<CleanupEntry> {
    let home = user_home();
    let mut entries = Vec::new();

    for &kind in CleanupKind::ALL {
        let entry = match kind {
            CleanupKind::Trash => {
                let sz = home
                    .as_ref()
                    .map(|h| dir_size_fast(&h.join(".local/share/Trash/files")))
                    .unwrap_or(0);
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail: "~/.local/share/Trash".into(),
                    available: home.is_some(),
                }
            }
            CleanupKind::UserCache => {
                let sz = home
                    .as_ref()
                    .map(|h| dir_size_fast(&h.join(".cache")))
                    .unwrap_or(0);
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail: "~/.cache".into(),
                    available: home.is_some(),
                }
            }
            CleanupKind::Thumbnails => {
                let sz = home
                    .as_ref()
                    .map(|h| dir_size_fast(&h.join(".cache/thumbnails")))
                    .unwrap_or(0);
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail: "~/.cache/thumbnails".into(),
                    available: home.is_some(),
                }
            }
            CleanupKind::BrowserCaches => {
                let dirs = [
                    ".cache/mozilla",
                    ".cache/chromium",
                    ".cache/google-chrome",
                    ".cache/BraveSoftware",
                    ".cache/zen",
                ];
                let sz: u64 = home
                    .as_ref()
                    .map(|h| dirs.iter().map(|d| dir_size_fast(&h.join(d))).sum())
                    .unwrap_or(0);
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail: "Firefox / Chromium / Brave / Zen".into(),
                    available: home.is_some(),
                }
            }
            CleanupKind::CargoCache => {
                let sz = home
                    .as_ref()
                    .map(|h| {
                        dir_size_fast(&h.join(".cargo/registry/cache"))
                            + dir_size_fast(&h.join(".cargo/registry/src"))
                            + dir_size_fast(&h.join(".cargo/git/checkouts"))
                    })
                    .unwrap_or(0);
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail: "~/.cargo/{registry,git}".into(),
                    available: home.is_some(),
                }
            }
            CleanupKind::NixStore => {
                let nix_exists = Path::new("/nix/store").is_dir();
                let gens = count_nixos_generations();
                let sz = if nix_exists {
                    du_bytes_quick(Path::new("/nix/store"))
                } else {
                    0
                };
                let detail = if gens > 0 {
                    format!("/nix/store · {gens} gen.")
                } else {
                    "/nix/store".into()
                };
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail,
                    available: nix_exists,
                }
            }
            CleanupKind::JournalLogs => {
                let p = Path::new("/var/log/journal");
                let exists = p.is_dir();
                let sz = if exists { du_bytes_quick(p) } else { 0 };
                CleanupEntry {
                    kind,
                    size_bytes: sz,
                    detail: "/var/log/journal (> 7d)".into(),
                    available: exists,
                }
            }
        };
        entries.push(entry);
    }

    entries
}

fn clear_dir_contents(dir: &Path, skip_names: &[&str]) -> Result<(), String> {
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return Ok(());
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return Ok(());
    }
    let rd = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if skip_names.iter().any(|s| *s == name_str) {
            continue;
        }
        let p = entry.path();
        // Use non-following file_type so symlinks to directories are unlinked safely
        // instead of failing or traversing outside the target cache directory.
        let is_real_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        if is_real_dir {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
    Ok(())
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn run_privileged_command(
    program: &str,
    args: &[&str],
) -> Result<std::process::ExitStatus, String> {
    let mut cmd = vexel_protocol::privilege::privileged_command(program)
        .ok_or_else(|| vexel_protocol::privilege::NO_ELEVATOR.to_string())?;
    cmd.args(args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())
}

fn execute_cleanup(kind: CleanupKind) -> Result<String, String> {
    let home = user_home();
    match kind {
        CleanupKind::Trash => {
            let Some(h) = home else {
                return Err("HOME not set".into());
            };
            let trash_root = user_trash_root().unwrap_or_else(|_| h.join(".local/share/Trash"));
            clear_dir_contents(&trash_root.join("files"), &[])?;
            clear_dir_contents(&trash_root.join("info"), &[])?;
            Ok(vexel_i18n::t("disk.clean.done_ok"))
        }
        CleanupKind::UserCache => {
            let Some(h) = home else {
                return Err("HOME not set".into());
            };
            clear_dir_contents(
                &h.join(".cache"),
                &["vexel-de", "vexel-os", "fontconfig", "vexel-fontconfig"],
            )?;
            Ok(vexel_i18n::t("disk.clean.done_ok"))
        }
        CleanupKind::Thumbnails => {
            let Some(h) = home else {
                return Err("HOME not set".into());
            };
            clear_dir_contents(&h.join(".cache/thumbnails"), &[])?;
            Ok(vexel_i18n::t("disk.clean.done_ok"))
        }
        CleanupKind::BrowserCaches => {
            let Some(h) = home else {
                return Err("HOME not set".into());
            };
            for sub in [
                ".cache/mozilla",
                ".cache/chromium",
                ".cache/google-chrome",
                ".cache/BraveSoftware",
                ".cache/zen",
            ] {
                clear_dir_contents(&h.join(sub), &[])?;
            }
            Ok(vexel_i18n::t("disk.clean.done_ok"))
        }
        CleanupKind::CargoCache => {
            let Some(h) = home else {
                return Err("HOME not set".into());
            };
            for sub in [
                ".cargo/registry/cache",
                ".cargo/registry/src",
                ".cargo/git/checkouts",
            ] {
                clear_dir_contents(&h.join(sub), &[])?;
            }
            Ok(vexel_i18n::t("disk.clean.done_ok"))
        }
        CleanupKind::NixStore => {
            // Prefer `nh clean all` if available, else `nix-collect-garbage --delete-older-than 7d`
            let status = if find_in_path("nh").is_some() {
                run_privileged_command("nh", &["clean", "all", "--keep-since", "7d", "--keep", "5"])
            } else {
                run_privileged_command("nix-collect-garbage", &["--delete-older-than", "7d"])
            };
            match status {
                Ok(s) if s.success() => Ok(vexel_i18n::t("disk.clean.done_ok")),
                Ok(s) => Err(format!("exit code {}", s.code().unwrap_or(-1))),
                Err(e) => Err(e),
            }
        }
        CleanupKind::JournalLogs => {
            match run_privileged_command("journalctl", &["--vacuum-time=7d"]) {
                Ok(s) if s.success() => Ok(vexel_i18n::t("disk.clean.done_ok")),
                Ok(s) => Err(format!("exit code {}", s.code().unwrap_or(-1))),
                Err(e) => Err(e),
            }
        }
    }
}

/// Parse `snapper -c home --jsonout list` output into sorted (newest-first) snapshots.
#[cfg(test)]
pub fn parse_snapper_json(raw: &str) -> Vec<HomeSnapshot> {
    serde_json::from_str::<serde_json::Value>(raw)
        .map(|v| parse_snapper_value(&v))
        .unwrap_or_default()
}

fn parse_snapper_value(val: &serde_json::Value) -> Vec<HomeSnapshot> {
    let arr = val.get("home").and_then(|v| v.as_array()).or_else(|| {
        val.as_object()
            .and_then(|m| m.values().next())
            .and_then(|v| v.as_array())
    });
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let id = item.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
        if id == 0 {
            continue;
        }
        let date = item
            .get("date")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let description = item
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let cleanup = item
            .get("cleanup")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        out.push(HomeSnapshot {
            id,
            date,
            description,
            cleanup,
            path: PathBuf::from(format!("/home/.snapshots/{id}/snapshot")),
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.id));
    out
}

/// Runs `snapper -c home …` as the calling user. vexel-os sets `ALLOW_GROUPS = wheel`
/// and `SYNC_ACL`, so no privilege escalation (and no password prompt) is needed.
fn snapper_home(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("snapper")
        .args(["-c", "home"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())
}

/// Turns a failed snapper call into a translated, user-facing message with the
/// tool's own explanation appended.
fn snapper_error(fallback_key: &str, out: &std::process::Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let lower = err.to_ascii_lowercase();
    if lower.contains("no permission") || lower.contains("permission denied") {
        return vexel_i18n::t("disk.snap.no_permission");
    }
    let base = vexel_i18n::t(fallback_key);
    if err.is_empty() {
        base
    } else {
        format!("{base}: {err}")
    }
}

/// `Ok(empty)` only when snapshots are not set up (no snapper, no `home` config);
/// every other failure is reported instead of looking like "no snapshots".
pub fn list_home_snapshots() -> Result<Vec<HomeSnapshot>, String> {
    let out = match snapper_home(&["--jsonout", "list"]) {
        Ok(out) => out,
        Err(_) => return Ok(Vec::new()),
    };
    if out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let val: serde_json::Value = serde_json::from_str(&stdout)
            .map_err(|e| format!("{}: {e}", vexel_i18n::t("disk.snap.list_failed")))?;
        return Ok(parse_snapper_value(&val));
    }
    let err = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if err.contains("unknown config") || err.contains("config 'home' not found") {
        return Ok(Vec::new());
    }
    Err(snapper_error("disk.snap.list_failed", &out))
}

pub fn create_home_snapshot(description: &str) -> Result<String, String> {
    let default_desc = vexel_i18n::t("disk.snap.default_desc");
    let desc = if description.trim().is_empty() {
        default_desc.as_str()
    } else {
        description.trim()
    };
    let out = snapper_home(&[
        "create",
        "--description",
        desc,
        "--cleanup-algorithm",
        "number",
    ])
    .map_err(|e| format!("{}: {e}", vexel_i18n::t("disk.snap.create_failed")))?;
    if out.status.success() {
        Ok(vexel_i18n::t("disk.snap.created"))
    } else {
        Err(snapper_error("disk.snap.create_failed", &out))
    }
}

pub fn delete_home_snapshot(id: u64) -> Result<String, String> {
    let out = snapper_home(&["delete", &id.to_string()])
        .map_err(|e| format!("{}: {e}", vexel_i18n::t("disk.snap.delete_failed")))?;
    if out.status.success() {
        Ok(vexel_i18n::tf(
            "disk.snap.deleted",
            &[("id", &id.to_string())],
        ))
    } else {
        Err(snapper_error("disk.snap.delete_failed", &out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, parent: Option<usize>, children: Vec<usize>, size: u64) -> DiskNode {
        DiskNode {
            name: name.into(),
            is_dir: true,
            size_bytes: size,
            item_count: children.len() as u64,
            parent,
            children,
        }
    }

    /// ~/Alt/Dokumente/x, ~/Dokumente/x and ~/Musik.
    fn home_tree() -> DiskTree {
        DiskTree {
            root_path: "/home/u".into(),
            nodes: vec![
                dir("u", None, vec![1, 4, 6], 60),
                dir("Alt", Some(0), vec![2], 30),
                dir("Dokumente", Some(1), vec![3], 30),
                dir("x", Some(2), vec![], 30),
                dir("Dokumente", Some(0), vec![5], 20),
                dir("x", Some(4), vec![], 20),
                dir("Musik", Some(0), vec![], 10),
            ],
            scan_duration_ms: 0,
            skipped_errors: 0,
        }
    }

    #[test]
    fn entries_of_a_removed_folder_have_no_path() {
        let mut tree = home_tree();
        assert_eq!(tree.full_path(0), Some("/home/u".into()));
        assert_eq!(tree.full_path(3), Some("/home/u/Alt/Dokumente/x".into()));
        assert!(tree.remove_node(1));
        // Never the path of the entry with the same name elsewhere.
        for gone in [1, 2, 3] {
            assert_eq!(tree.full_path(gone), None);
        }
        assert_eq!(tree.full_path(5), Some("/home/u/Dokumente/x".into()));
        assert_eq!(tree.full_path(99), None);
    }

    #[test]
    fn entries_are_found_by_path() {
        let mut tree = home_tree();
        for id in 1..tree.nodes.len() {
            assert_eq!(tree.find_path(&tree.full_path(id).unwrap()), Some(id));
        }
        assert_eq!(tree.find_path(Path::new("/home/u")), None);
        assert_eq!(tree.find_path(Path::new("/home/u/Alt/y")), None);
        assert_eq!(tree.find_path(Path::new("/srv")), None);
        tree.remove_node(1);
        assert_eq!(tree.find_path(Path::new("/home/u/Alt/Dokumente/x")), None);
    }

    #[test]
    fn a_view_inside_a_removed_folder_moves_out_of_it() {
        let mut tree = home_tree();
        let (mut current, mut selected) = (2, Some(3));
        assert!(tree.remove_and_follow(1, &mut current, &mut selected));
        assert_eq!((current, selected), (0, Some(4)));
    }

    #[test]
    fn removing_an_entry_only_moves_the_selection_that_went_with_it() {
        // Another entry is selected: it stays selected.
        let mut tree = home_tree();
        let (mut current, mut selected) = (0, Some(6));
        assert!(tree.remove_and_follow(1, &mut current, &mut selected));
        assert_eq!((current, selected), (0, Some(6)));
        // The selected one goes: the next takes its place, at the end the one before.
        let mut tree = home_tree();
        let mut selected = Some(4);
        assert!(tree.remove_and_follow(4, &mut current, &mut selected));
        assert_eq!(selected, Some(6));
        assert!(tree.remove_and_follow(6, &mut current, &mut selected));
        assert_eq!(selected, Some(1));
        assert!(tree.remove_and_follow(1, &mut current, &mut selected));
        assert_eq!((current, selected), (0, None));
        // The scanned folder itself is never removed.
        assert!(!tree.remove_and_follow(0, &mut current, &mut selected));
    }

    #[test]
    fn sparse_files_count_what_they_occupy() {
        let tmp = std::env::temp_dir().join(format!("vexel_disk_sparse_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let sparse = tmp.join("disk.img");
        fs::File::create(&sparse).unwrap().set_len(1 << 30).unwrap();
        let meta = fs::symlink_metadata(&sparse).unwrap();
        // A 1 GiB image that was only truncated takes (next to) nothing…
        assert!(allocated_bytes(&meta, true) < 1 << 20);
        // …unless the filesystem never reports blocks: then the length is all there is.
        if meta.blocks() == 0 {
            assert_eq!(allocated_bytes(&meta, false), 1 << 30);
        }
        let (tx, _rx) = mpsc::channel();
        let tree = scan_directory_tree(&tmp, &ScanToken::never(), &tx, &None);
        assert!(tree.total_bytes() < 1 << 20, "{}", tree.total_bytes());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_snapper_json_sorted_newest_first() {
        let raw = r#"{
            "home": [
                {"number": 0, "date": "", "description": "current", "cleanup": ""},
                {"number": 2, "date": "2026-12-14 10:00:00", "description": "timeline", "cleanup": "timeline"},
                {"number": 5, "date": "2026-12-14 14:30:00", "description": "Before update", "cleanup": "number"}
            ]
        }"#;
        let snaps = parse_snapper_json(raw);
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].id, 5);
        assert_eq!(snaps[0].description, "Before update");
        assert_eq!(snaps[0].path, PathBuf::from("/home/.snapshots/5/snapshot"));
        assert_eq!(snaps[1].id, 2);
    }

    #[test]
    fn formats_bytes_human_readable() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
    }

    #[test]
    fn scans_temp_directory_deduplicates_hardlinks_and_updates_on_remove() {
        let tmp = std::env::temp_dir().join(format!("vexel-disk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sub")).unwrap();
        let data = vec![42u8; 16_384];
        fs::write(tmp.join("sub/a.bin"), &data).unwrap();
        // Create hardlink to verify we don't double-count
        let _ = fs::hard_link(tmp.join("sub/a.bin"), tmp.join("sub/a_link.bin"));
        fs::write(tmp.join("b.bin"), vec![7u8; 8_192]).unwrap();

        let (tx, _rx) = mpsc::channel();
        let cancel = ScanToken::never();
        let mut tree = scan_directory_tree(&tmp, &cancel, &tx, &None);

        assert!(tree.total_bytes() >= 24_576);
        assert_eq!(tree.nodes[0].children.len(), 2);

        // Biggest child should be sorted first (`sub`)
        let first_child = tree.nodes[0].children[0];
        assert_eq!(tree.nodes[first_child].name, "sub");
        assert_eq!(tree.full_path(first_child), Some(tmp.join("sub")));

        let before = tree.total_bytes();
        let sub_bytes = tree.nodes[first_child].size_bytes;
        assert!(tree.remove_node(first_child));
        assert_eq!(tree.total_bytes(), before - sub_bytes);
        assert_eq!(tree.nodes[0].children.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn protects_critical_system_paths() {
        assert!(is_protected_path(Path::new("/")));
        assert!(is_protected_path(Path::new("/nix/store")));
        assert!(is_protected_path(Path::new("/etc")));
        assert!(!is_protected_path(Path::new("/tmp/some-junk-dir")));
    }

    #[test]
    fn trash_encoding_and_symlink_safe_cleanup_work() {
        assert_eq!(
            trash_percent_encode(Path::new("/home/ml/My File #1%.txt")),
            "/home/ml/My%20File%20%231%25.txt"
        );
        let date = format_trash_deletion_date();
        assert_eq!(date.len(), 19, "expected YYYY-MM-DDThh:mm:ss, got {date}");
        assert_eq!(&date[10..11], "T");

        let base = std::env::temp_dir().join(format!("vexel-disk-clean-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let cache = base.join("cache");
        let outside = base.join("outside");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"important").unwrap();
        fs::write(cache.join("junk.bin"), b"1234").unwrap();
        std::os::unix::fs::symlink(&outside, cache.join("link_to_outside")).unwrap();

        clear_dir_contents(&cache, &[]).unwrap();
        assert!(!cache.join("junk.bin").exists());
        assert!(!cache.join("link_to_outside").exists());
        assert!(
            outside.join("keep.txt").exists(),
            "symlink target must never be deleted by clear_dir_contents"
        );

        // Also verify item_count accuracy on scan + remove_node
        let (tx, _rx) = mpsc::channel();
        let cancel = ScanToken::never();
        let mut tree = scan_directory_tree(&outside, &cancel, &tx, &None);
        assert_eq!(tree.nodes[0].item_count, 1);
        let child = tree.nodes[0].children[0];
        assert!(tree.remove_node(child));
        assert_eq!(tree.nodes[0].item_count, 0);

        let _ = fs::remove_dir_all(&base);
    }
}
