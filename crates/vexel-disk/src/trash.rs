//! Moving to the Freedesktop trash, emptying it, and deleting for good.
//!
//! Uses the same places as VEXEL Files (`vexel-files/src/trash.rs`): the home trash, and
//! `.Trash-$uid` at the top of other drives. What Disk throws away can be restored there, and
//! nothing is copied from one drive to another just to be thrown away.
//! <https://specifications.freedesktop.org/trash-spec/latest/>

use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use vexel_i18n::format_bytes;
use vexel_protocol::sys::transfer::{sync_drive, tree_stamp};
use vexel_protocol::sys::trash::{check_layout, try_lock, Access};

use crate::scanner::{dir_size, is_protected_path, statvfs_space};

/// A mounted file system: where, and which device it is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    point: PathBuf,
    source: String,
    /// A drive of this machine, not a network share or an unknown FUSE program.
    local: bool,
}

/// Local file systems whose mounts do not name a device under `/dev/`; the same list as in
/// VEXEL Files, so that both know the same trashes.
const LOCAL_FS: [&[u8]; 11] = [
    b"tmpfs",
    b"zfs",
    b"btrfs",
    b"bcachefs",
    b"overlay",
    b"ecryptfs",
    b"fuse.gocryptfs",
    b"fuse.cryfs",
    b"fuse.encfs",
    b"fuse.mergerfs",
    b"fuse.bindfs",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashDir {
    base: PathBuf,
    /// Top of the drive for `.Trash-$uid`, whose `.trashinfo` paths are relative to it;
    /// `None` for the home trash.
    topdir: Option<PathBuf>,
}

impl TrashDir {
    fn files(&self) -> PathBuf {
        self.base.join("files")
    }

    fn info(&self) -> PathBuf {
        self.base.join("info")
    }

    fn info_file(&self, name: &OsStr) -> PathBuf {
        let mut file = name.to_os_string();
        file.push(".trashinfo");
        self.info().join(file)
    }

    fn ensure(&self) -> io::Result<()> {
        check_layout(&self.base, self.topdir.as_deref())?;
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true).mode(0o700);
        dir.create(self.files())?;
        dir.create(self.info())
    }

    /// Whether this is a real trash of ours and not, say, a link on a USB stick that would
    /// have some other folder emptied.
    fn is_genuine(&self) -> bool {
        check_layout(&self.base, self.topdir.as_deref()).is_ok() && self.files().is_dir()
    }

    /// How the trash is shown: `~/.local/share/Trash`, or the drive it is on.
    fn label(&self) -> String {
        if let Some(top) = &self.topdir {
            return top.display().to_string();
        }
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        match home.and_then(|h| self.base.strip_prefix(h).ok().map(Path::to_path_buf)) {
            Some(rest) => format!("~/{}", rest.display()),
            None => self.base.display().to_string(),
        }
    }
}

/// The trashes and mounts of this machine.
#[derive(Debug, Clone)]
pub struct Places {
    home: TrashDir,
    mounts: Vec<Mount>,
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// `\040`-style escapes of the /proc mount tables.
fn unescape_octal(s: &[u8]) -> OsString {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s.get(i + 1..i + 4) {
            Some(d) if s[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)) => {
                let n = d.iter().fold(0u32, |n, c| n * 8 + u32::from(c - b'0'));
                out.push(n as u8);
                i += 4;
            }
            _ => {
                out.push(s[i]);
                i += 1;
            }
        }
    }
    OsString::from_vec(out)
}

/// Parses `/proc/self/mountinfo`.
fn parse_mountinfo(raw: &[u8]) -> Vec<Mount> {
    raw.split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|&b| b == b' ');
            let point = unescape_octal(fields.nth(4)?).into();
            // Optional fields end with a lone "-", then follow type and source.
            fields.find(|f| *f == b"-")?;
            let fs_type = fields.next()?;
            let source = fields.next()?;
            Some(Mount {
                point,
                local: source.starts_with(b"/dev/") || LOCAL_FS.contains(&fs_type),
                source: String::from_utf8_lossy(source).into_owned(),
            })
        })
        .collect()
}

impl Places {
    pub fn detect() -> Result<Self, String> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|h| !h.is_empty())
                    .map(|h| Path::new(&h).join(".local/share"))
            })
            .ok_or("HOME not set")?;
        Ok(Self {
            home: TrashDir {
                base: data.join("Trash"),
                topdir: None,
            },
            mounts: parse_mountinfo(&fs::read("/proc/self/mountinfo").unwrap_or_default()),
        })
    }

    /// The mount `path` lies on.
    fn mount_of(&self, path: &Path) -> Option<&Mount> {
        self.mounts
            .iter()
            .filter(|m| path.starts_with(&m.point))
            // The last one wins: it covers earlier mounts at the same place.
            .max_by_key(|m| m.point.components().count())
    }

    /// Whether `path` is a mounted drive or has one somewhere below it. Deleting such a
    /// folder would empty the drive, which the scan does not even count.
    fn has_mount(&self, path: &Path) -> bool {
        if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            return false;
        }
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.mounts.iter().any(|m| m.point.starts_with(&path))
    }

    /// The trash at the top of the drive `path` is on, created if needed. `None` for drives
    /// where VEXEL Files would not look for one (network shares) or nothing may be created.
    fn drive_trash(&self, path: &Path) -> Option<TrashDir> {
        let mount = self.mount_of(path)?;
        if !mount.local {
            return None;
        }
        let top = &mount.point;
        // A `.Trash` set up by the administrator must be sticky and no link.
        let shared = top.join(".Trash");
        let shared_ok =
            fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0);
        let candidates = [
            shared_ok.then(|| shared.join(uid().to_string())),
            Some(top.join(format!(".Trash-{}", uid()))),
        ];
        candidates
            .into_iter()
            .flatten()
            .map(|base| TrashDir {
                base,
                topdir: Some(top.clone()),
            })
            .find(|t| t.ensure().is_ok() && t.is_genuine())
    }

    /// Every trash there is, the home trash first.
    fn all(&self) -> Vec<TrashDir> {
        let mut found = vec![self.home.clone()];
        for mount in self.mounts.iter().filter(|m| m.local) {
            let top = &mount.point;
            for base in [
                top.join(".Trash").join(uid().to_string()),
                top.join(format!(".Trash-{}", uid())),
            ] {
                found.push(TrashDir {
                    base,
                    topdir: Some(top.clone()),
                });
            }
        }
        // A drive mounted twice has one trash.
        let mut seen = std::collections::HashSet::new();
        found.retain(|t| {
            t.is_genuine() && fs::metadata(t.files()).is_ok_and(|m| seen.insert((m.dev(), m.ino())))
        });
        found
    }

    /// Bytes in all trashes, and where they are.
    pub fn measure(&self) -> (u64, String) {
        let mut labels = vec![self.home.label()];
        let mut total = 0;
        for trash in self.all() {
            let size = dir_size(&trash.files());
            total += size;
            if trash.topdir.is_some() && size > 0 {
                labels.push(trash.label());
            }
        }
        (total, labels.join(" · "))
    }

    /// Moves `path` to the trash of its drive, or to the home trash.
    pub fn trash(&self, path: &Path) -> Result<(), String> {
        let path = &std::path::absolute(path).map_err(|e| e.to_string())?;
        self.check_removable(path)?;
        fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        // Links on the way hide which drive it is on.
        let path = &match (path.parent().map(fs::canonicalize), path.file_name()) {
            (Some(Ok(dir)), Some(name)) => dir.join(name),
            _ => path.clone(),
        };
        self.home.ensure().map_err(|e| e.to_string())?;
        // On the same file system this is all it takes. The device numbers do not tell: they
        // differ between btrfs subvolumes and are equal for bind mounts.
        match put(&self.home, path, move_noreplace) {
            Err(PutError::OtherDrive) => {}
            other => return other.map_err(PutError::message),
        }
        if let Some(trash) = self.drive_trash(path) {
            match put(&trash, path, move_noreplace) {
                Err(PutError::OtherDrive) => {}
                other => return other.map_err(PutError::message),
            }
        }
        self.check_room(path)?;
        put(&self.home, path, copy_then_remove).map_err(PutError::message)
    }

    /// Refuses a copy into the home trash that would not fit there.
    fn check_room(&self, path: &Path) -> Result<(), String> {
        let device = |p: &Path| {
            let source = self.mount_of(p)?.source.as_str();
            source.starts_with("/dev/").then_some(source)
        };
        let home = fs::canonicalize(&self.home.base).unwrap_or_else(|_| self.home.base.clone());
        if device(path).is_some() && device(path) == device(&home) {
            // Two btrfs subvolumes: the copy shares its blocks with the original.
            return Ok(());
        }
        let needed = match fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => dir_size(path),
            Ok(m) => m.blocks().saturating_mul(512),
            Err(e) => return Err(e.to_string()),
        };
        match statvfs_space(&self.home.files()) {
            Some((_, _, free)) if free <= needed => Err(vexel_i18n::tf(
                "disk.err.trash_full",
                &[
                    ("size", &format_bytes(needed)),
                    ("free", &format_bytes(free)),
                ],
            )),
            _ => Ok(()),
        }
    }

    /// Deletes a file or folder for good.
    pub fn delete(&self, path: &Path) -> Result<(), String> {
        self.check_removable(path)?;
        remove_tree(path).map_err(|e| e.to_string())
    }

    fn check_removable(&self, path: &Path) -> Result<(), String> {
        if is_protected_path(path) {
            return Err(vexel_i18n::t("disk.err.protected_path"));
        }
        if self.has_mount(path) {
            return Err(vexel_i18n::t("disk.err.has_mount"));
        }
        Ok(())
    }

    /// Empties every trash. An item that cannot be deleted keeps its `.trashinfo`, so it
    /// still shows up in the trash and can be restored.
    pub fn empty(&self, left: &mut Leftovers) {
        for trash in self.all() {
            let _empty = match try_lock(&trash.files(), Access::Empty) {
                Ok(lock) => lock,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    left.add(&trash.files(), e.to_string());
                    continue;
                }
            };
            self.clear_folder(&trash.files(), &[], left);
            for entry in fs::read_dir(trash.info()).into_iter().flatten().flatten() {
                let info = entry.path();
                if info.extension().is_none_or(|ext| ext != "trashinfo") {
                    continue;
                }
                let item_gone = info.file_stem().is_some_and(|name| {
                    fs::symlink_metadata(trash.files().join(name))
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                });
                if item_gone {
                    let _ = fs::remove_file(info);
                }
            }
            let _ = fs::remove_file(trash.base.join("directorysizes"));
        }
    }

    /// Deletes everything in `dir` except the names in `skip`. Links are removed, never
    /// followed. A folder that does not exist is empty.
    pub fn clear_folder(&self, dir: &Path, skip: &[&str], left: &mut Leftovers) {
        let entries = match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => fs::read_dir(dir),
            Ok(_) => {
                left.add(dir, vexel_i18n::t("disk.err.is_link"));
                return;
            }
            Err(e) => Err(e),
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(e) => {
                left.add(dir, e.to_string());
                return;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if skip.iter().any(|s| entry.file_name() == *s) {
                continue;
            }
            if self.has_mount(&path) {
                left.add(&path, vexel_i18n::t("disk.err.has_mount"));
                continue;
            }
            match remove_tree(&path) {
                // Gone already: a program tidied up its own cache.
                Err(e) if e.kind() != io::ErrorKind::NotFound => left.add(&path, e.to_string()),
                _ => {}
            }
        }
    }
}

/// What a clean-up could not delete.
#[derive(Debug, Default)]
pub struct Leftovers {
    count: usize,
    first: Option<String>,
}

impl Leftovers {
    fn add(&mut self, path: &Path, error: String) {
        self.count += 1;
        self.first
            .get_or_insert_with(|| format!("{}: {error}", path.display()));
    }

    pub fn into_result(self) -> Result<(), String> {
        match self.first {
            None => Ok(()),
            Some(first) => Err(vexel_i18n::tf(
                "disk.clean.leftovers",
                &[("count", &self.count.to_string()), ("error", &first)],
            )),
        }
    }
}

#[derive(Debug)]
enum PutError {
    /// Source and trash are on different file systems; nothing was changed.
    OtherDrive,
    /// Nothing was changed.
    Failed(String),
    /// The item is complete in the trash, but the original could not be removed entirely.
    OriginalLeft(String),
    /// The copy is published. Keep its info and leave the source alone.
    Changed(String),
}

impl PutError {
    fn message(self) -> String {
        match self {
            PutError::OtherDrive => io::Error::from_raw_os_error(libc::EXDEV).to_string(),
            PutError::Failed(e) | PutError::Changed(e) => e,
            PutError::OriginalLeft(e) => {
                vexel_i18n::tf("disk.err.trash_original_left", &[("error", &e)])
            }
        }
    }
}

impl From<io::Error> for PutError {
    fn from(e: io::Error) -> Self {
        if e.raw_os_error() == Some(libc::EXDEV) {
            PutError::OtherDrive
        } else {
            PutError::Failed(e.to_string())
        }
    }
}

/// Longest item names to try: with `.trashinfo` they fill up the 255 bytes of most file
/// systems, or the 143 bytes of encrypted ones.
const MAX_NAMES: [usize; 2] = [255 - 10, 143 - 10];

/// Name of an item in the trash: `a.txt`, then `a.2.txt` and so on, shortened to `max` bytes.
fn item_name(base: &str, n: u32, max: usize) -> String {
    let (stem, ext) = match base.rfind('.') {
        // What follows a late dot in a long name is no extension.
        Some(i) if i > 0 && base.len() - i <= 32 => base.split_at(i),
        _ => (base, ""),
    };
    let number = if n <= 1 {
        String::new()
    } else {
        format!(".{n}")
    };
    let mut keep = stem.len().min(max - number.len() - ext.len());
    while !stem.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{}{number}{ext}", &stem[..keep])
}

/// Reserves a free name for `base` by creating its info file, as the specification asks.
/// Returns the place of the item, and the info file with its path.
fn reserve_name(trash: &TrashDir, base: &str) -> io::Result<(PathBuf, PathBuf, fs::File)> {
    let mut limits = MAX_NAMES.into_iter();
    let mut max = limits.next().unwrap_or(255);
    let mut n = 1u32;
    loop {
        let name = item_name(base, n, max);
        let dst = trash.files().join(&name);
        if fs::symlink_metadata(&dst).is_ok() {
            n += 1;
            continue;
        }
        let info_path = trash.info_file(OsStr::new(&name));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => return Ok((dst, info_path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => {
                max = limits.next().ok_or(e)?;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Puts `path` into `trash` with `transfer`, under a free name and with its `.trashinfo`.
fn put(
    trash: &TrashDir,
    path: &Path,
    transfer: impl FnOnce(&Path, &Path) -> Result<(), PutError>,
) -> Result<(), PutError> {
    let _transfer = try_lock(&trash.files(), Access::Transfer)?;
    // Any name will do in the trash, the `.trashinfo` knows the original one byte for byte.
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| {
            PutError::Failed(io::Error::from(io::ErrorKind::InvalidInput).to_string())
        })?;
    let stored = match &trash.topdir {
        Some(top) => path.strip_prefix(top).unwrap_or(path),
        None => path,
    };
    let content = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode(stored),
        deletion_date()
    );

    let (dst, info_path, mut info) =
        reserve_name(trash, &base).map_err(|e| PutError::Failed(e.to_string()))?;
    let result = info
        .write_all(content.as_bytes())
        .map_err(|e| PutError::Failed(e.to_string()))
        .and_then(|()| transfer(path, &dst));
    if matches!(result, Err(PutError::OtherDrive | PutError::Failed(_))) {
        let _ = fs::remove_file(&info_path);
    }
    result
}

/// Renames without ever replacing `dst`.
fn move_noreplace(src: &Path, dst: &Path) -> Result<(), PutError> {
    let result = match rename_noreplace(src, dst) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            // A folder must be writable to get another parent, because its `..` changes.
            // One of ours without write permission gets it for the move.
            let mode = fs::symlink_metadata(src)
                .ok()
                .filter(|m| m.is_dir() && m.mode() & 0o200 == 0)
                .map(|m| m.mode() & 0o7777);
            match mode {
                Some(mode)
                    if fs::set_permissions(src, fs::Permissions::from_mode(mode | 0o200))
                        .is_ok() =>
                {
                    let moved = rename_noreplace(src, dst);
                    let now_at = if moved.is_ok() { dst } else { src };
                    let _ = fs::set_permissions(now_at, fs::Permissions::from_mode(mode));
                    moved
                }
                _ => Err(e),
            }
        }
        other => other,
    };
    Ok(result?)
}

fn rename_noreplace(src: &Path, dst: &Path) -> io::Result<()> {
    let c_src = CString::new(src.as_os_str().as_bytes())?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())?;
    // SAFETY: both are valid C strings for the duration of the call.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            c_src.as_ptr(),
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // Not every file system knows the flag.
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            if fs::symlink_metadata(dst).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(src, dst)
        }
        _ => Err(err),
    }
}

fn copy_item(src: &Path, dst: &Path) -> Result<(), PutError> {
    let output = Command::new("cp")
        .args(["-a", "--reflink=auto", "-T", "--"])
        .arg(src)
        .arg(dst)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&output.stderr);
    Err(PutError::Failed(
        err.lines().next().unwrap_or("cp").to_string(),
    ))
}

fn copy_then_remove(src: &Path, dst: &Path) -> Result<(), PutError> {
    copy_with(src, dst, copy_item)
}

/// Publish only a finished copy. In particular, cp must never overwrite an item
/// that appeared while this job was running or clean it up after a failed copy.
fn copy_with(
    src: &Path,
    dst: &Path,
    copy: impl FnOnce(&Path, &Path) -> Result<(), PutError>,
) -> Result<(), PutError> {
    let source = tree_stamp(src)?;
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let drive = fs::File::open(parent)?;
    let mut n = 0u64;
    let stage = loop {
        let stage = parent.join(format!(".vexel-disk-{}-{n}.part", std::process::id()));
        n += 1;
        if stage == dst {
            continue;
        }
        match fs::DirBuilder::new().mode(0o700).create(&stage) {
            Ok(()) => break stage,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let staged = stage.join("item");
    let publish = (|| {
        copy(src, &staged)?;
        let target = tree_stamp(&staged)?;
        move_noreplace(&staged, dst)?;
        Ok::<_, PutError>(target)
    })();
    if publish.is_err() {
        let _ = remove_tree(&staged);
    }
    let _ = fs::remove_dir(&stage);
    let target = publish?;
    // Both sides may change while the drive flushes a large transfer.
    sync_drive(Some(&drive)).map_err(|e| PutError::Changed(e.to_string()))?;
    if !tree_stamp(dst).is_ok_and(|stamp| stamp == target) {
        return Err(PutError::Changed(vexel_i18n::tf(
            "files.err.target_changed",
            &[("path", &dst.display().to_string())],
        )));
    }
    if !tree_stamp(src).is_ok_and(|stamp| stamp == source) {
        return Err(PutError::Changed(vexel_i18n::tf(
            "files.err.source_changed",
            &[("path", &src.display().to_string())],
        )));
    }
    remove_tree(src).map_err(|e| PutError::OriginalLeft(e.to_string()))
}

/// Deletes a file, link or folder. Folders without write permission (Go's module cache,
/// copies from /nix/store) get it first, or nothing in them could be deleted.
fn remove_tree(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return fs::remove_file(path);
    }
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_folders_writable(path);
            fs::remove_dir_all(path)
        }
        other => other,
    }
}

fn make_folders_writable(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let mode = meta.mode() & 0o7777;
        if mode & 0o700 != 0o700 {
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(mode | 0o700));
        }
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(entry.path());
            }
        }
    }
}

fn percent_encode(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Now, as `YYYY-MM-DDThh:mm:ss` local time.
fn deletion_date() -> String {
    // SAFETY: both calls only write to the variables passed in.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(parent: &Path, name: &str) -> Self {
            let dir = parent.join(format!("vexel-disk-trash-{name}-{}", std::process::id()));
            let _ = remove_tree(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = remove_tree(&self.0);
        }
    }

    fn places(home: &Path, mounts: &[&Path]) -> Places {
        Places {
            home: TrashDir {
                base: home.join("Trash"),
                topdir: None,
            },
            mounts: mounts
                .iter()
                .map(|p| Mount {
                    point: p.to_path_buf(),
                    source: format!("/dev/fake{}", p.display()),
                    local: true,
                })
                .collect(),
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    }

    /// A folder on another file system than the temp folder, where the machine has one.
    fn other_drive(home: &Path, name: &str) -> Option<TempDir> {
        let shm = Path::new("/dev/shm");
        let dev = |p: &Path| fs::metadata(p).map(|m| m.dev()).ok();
        (dev(shm).is_some() && dev(shm) != dev(home)).then(|| TempDir::new(shm, name))
    }

    #[test]
    fn mountinfo_with_blanks_and_optional_fields() {
        let raw = b"25 1 8:1 / / rw shared:1 - ext4 /dev/sda1 rw\n\
            26 25 8:17 / /mnt/My\\040Disk rw - btrfs /dev/sdb1 rw\n\
            27 25 0:50 / /mnt/nas rw shared:9 master:2 - nfs4 nas:/x rw\n\
            28 25 0:51 / /tank rw - zfs tank/data rw\n\n";
        let mounts = parse_mountinfo(raw);
        let got: Vec<_> = mounts
            .iter()
            .map(|m| (m.point.to_str().unwrap(), m.source.as_str(), m.local))
            .collect();
        assert_eq!(
            got,
            [
                ("/", "/dev/sda1", true),
                ("/mnt/My Disk", "/dev/sdb1", true),
                ("/mnt/nas", "nas:/x", false),
                ("/tank", "tank/data", true)
            ]
        );
    }

    #[test]
    fn same_name_twice_and_read_only_folders_go_to_the_home_trash() {
        let tmp = TempDir::new(&std::env::temp_dir(), "home");
        let p = places(&tmp.0, &[Path::new("/")]);
        let f = tmp.0.join("a b.txt");
        for text in ["one", "two"] {
            fs::write(&f, text).unwrap();
            p.trash(&f).unwrap();
        }
        assert_eq!(names(&p.home.files()), ["a b.2.txt", "a b.txt"]);
        let info = fs::read_to_string(p.home.info_file(OsStr::new("a b.txt"))).unwrap();
        assert!(info.contains("a%20b.txt\nDeletionDate=2"), "{info}");

        let ro = tmp.0.join("ro");
        fs::create_dir(&ro).unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
        p.trash(&ro).unwrap();
        let there = p.home.files().join("ro");
        assert_eq!(fs::metadata(there).unwrap().mode() & 0o777, 0o555);

        // A name that is no UTF-8 is kept in the info file.
        let odd = tmp.0.join(OsStr::from_bytes(b"gr\xfcn"));
        fs::write(&odd, "x").unwrap();
        p.trash(&odd).unwrap();
        let info = fs::read_to_string(p.home.info_file(OsStr::new("gr\u{fffd}n"))).unwrap();
        assert!(info.contains("/gr%FCn\n"), "{info}");
    }

    #[test]
    fn another_drive_uses_its_own_trash() {
        let tmp = TempDir::new(&std::env::temp_dir(), "drive");
        let Some(drive) = other_drive(&tmp.0, "drive") else {
            return;
        };
        let p = places(&tmp.0, &[Path::new("/"), &drive.0]);
        fs::create_dir_all(drive.0.join("films/old")).unwrap();
        fs::write(drive.0.join("films/old/a.mkv"), vec![1u8; 9000]).unwrap();
        p.trash(&drive.0.join("films/old")).unwrap();

        assert!(names(&p.home.files()).is_empty(), "nothing copied home");
        let trash = drive.0.join(format!(".Trash-{}", uid()));
        assert_eq!(names(&trash.join("files")), ["old"]);
        let info = fs::read_to_string(trash.join("info/old.trashinfo")).unwrap();
        assert!(info.contains("\nPath=films/old\n"), "{info}");

        // It counts and is emptied like the home trash.
        let (size, label) = p.measure();
        assert!(size >= 9000, "{size}");
        assert!(label.contains(drive.0.to_str().unwrap()), "{label}");
        let mut left = Leftovers::default();
        p.empty(&mut left);
        left.into_result().unwrap();
        assert!(names(&trash.join("files")).is_empty());
        assert!(names(&trash.join("info")).is_empty());
    }

    #[test]
    fn a_folder_reached_through_a_link_uses_the_trash_of_its_drive() {
        let tmp = TempDir::new(&std::env::temp_dir(), "via-link");
        let Some(drive) = other_drive(&tmp.0, "via-link") else {
            return;
        };
        let p = places(&tmp.0, &[Path::new("/"), &drive.0]);
        fs::write(drive.0.join("film"), "x").unwrap();
        let link = tmp.0.join("films");
        std::os::unix::fs::symlink(&drive.0, &link).unwrap();
        p.trash(&link.join("film")).unwrap();
        assert!(names(&p.home.files()).is_empty(), "copied home");
        let trash = drive.0.join(format!(".Trash-{}", uid()));
        assert_eq!(names(&trash.join("files")), ["film"]);
    }

    #[test]
    fn a_home_trash_linked_elsewhere_is_measured_and_emptied() {
        let tmp = TempDir::new(&std::env::temp_dir(), "home-link");
        let p = places(&tmp.0, &[Path::new("/")]);
        fs::create_dir(tmp.0.join("big")).unwrap();
        std::os::unix::fs::symlink(tmp.0.join("big"), tmp.0.join("Trash")).unwrap();
        let file = tmp.0.join("a");
        fs::write(&file, vec![1u8; 9000]).unwrap();
        p.trash(&file).unwrap();
        assert!(p.measure().0 >= 9000);
        let mut left = Leftovers::default();
        p.empty(&mut left);
        left.into_result().unwrap();
        assert!(names(&tmp.0.join("big/files")).is_empty());
    }

    #[test]
    fn long_names_are_shortened_in_the_trash() {
        assert_eq!(item_name("a.txt", 2, 245), "a.2.txt");
        assert_eq!(item_name(".bashrc", 3, 245), ".bashrc.3");
        let long = format!("{}.pdf", "\u{fc}".repeat(125));
        for max in MAX_NAMES {
            let name = item_name(&long, 5000, max);
            assert!(name.len() <= max && name.ends_with(".5000.pdf"), "{name}");
        }
        let tmp = TempDir::new(&std::env::temp_dir(), "long");
        let p = places(&tmp.0, &[Path::new("/")]);
        fs::write(tmp.0.join(&long), "x").unwrap();
        p.trash(&tmp.0.join(&long)).unwrap();
        assert_eq!(names(&p.home.files()).len(), 1);
        let info = p.home.info().join(&names(&p.home.info())[0]);
        let info = fs::read_to_string(info).unwrap();
        assert!(info.contains(&format!("{}.pdf\n", "%C3%BC".repeat(125))));
    }

    #[test]
    fn a_trash_made_by_somebody_else_is_not_used() {
        let tmp = TempDir::new(&std::env::temp_dir(), "own");
        let mine = tmp.0.join("mine");
        fs::create_dir(&mine).unwrap();
        fs::set_permissions(&tmp.0, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(check_layout(&mine, Some(&tmp.0)).is_ok());
        let foreign = Path::new("/proc/1");
        if fs::metadata(foreign).is_ok_and(|m| m.uid() != uid()) {
            assert!(check_layout(foreign, Some(&tmp.0)).is_err());
        }
    }

    #[test]
    fn a_failed_copy_leaves_the_original_and_no_rest() {
        let tmp = TempDir::new(&std::env::temp_dir(), "copy");
        let Some(share) = other_drive(&tmp.0, "copy") else {
            return;
        };
        // No drive trash here: only the copy is left.
        let mut p = places(&tmp.0, &[Path::new("/")]);
        p.mounts[0].source = "nas:/x".into();
        p.mounts[0].local = false;
        let dir = share.0.join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a"), "a").unwrap();
        fs::write(dir.join("secret"), "s").unwrap();
        fs::set_permissions(dir.join("secret"), fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(dir.join("secret")).is_err() {
            assert!(p.trash(&dir).is_err());
            assert_eq!(names(&dir), ["a", "secret"]);
            assert!(names(&p.home.files()).is_empty());
            assert!(names(&p.home.info()).is_empty());
        }
        fs::set_permissions(dir.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
        p.trash(&dir).unwrap();
        assert!(!dir.exists());
        assert_eq!(names(&p.home.files().join("dir")), ["a", "secret"]);
        assert_eq!(names(&p.home.info()), ["dir.trashinfo"]);
    }

    #[test]
    fn a_cross_drive_copy_keeps_later_edits_and_never_steals_the_destination() {
        let tmp = TempDir::new(&std::env::temp_dir(), "copy-change");
        let p = places(&tmp.0, &[Path::new("/")]);
        p.home.ensure().unwrap();
        let src = tmp.0.join("dir");
        let dst = p.home.files().join("dir");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("note"), "old").unwrap();
        let result = put(&p.home, &src, |src, dst| {
            copy_with(src, dst, |src, staged| {
                copy_item(src, staged)?;
                assert!(!dst.exists());
                fs::write(src.join("note"), "edited after copying")?;
                Ok(())
            })
        });
        assert!(matches!(result, Err(PutError::Changed(_))));
        assert_eq!(
            fs::read_to_string(src.join("note")).unwrap(),
            "edited after copying"
        );
        assert_eq!(fs::read_to_string(dst.join("note")).unwrap(), "old");
        assert_eq!(names(&p.home.files()), ["dir"]);
        assert_eq!(names(&p.home.info()), ["dir.trashinfo"]);

        let source = tmp.0.join("report");
        fs::write(&source, "source").unwrap();
        assert!(put(&p.home, &source, |src, dst| {
            copy_with(src, dst, |src, staged| {
                copy_item(src, staged)?;
                fs::write(dst, "keep")?;
                Ok(())
            })
        })
        .is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), "source");
        assert_eq!(
            fs::read_to_string(p.home.files().join("report")).unwrap(),
            "keep"
        );
        assert_eq!(names(&p.home.files()), ["dir", "report"]);
        assert_eq!(names(&p.home.info()), ["dir.trashinfo"]);
    }

    #[test]
    fn folders_with_a_mounted_drive_inside_are_refused() {
        let tmp = TempDir::new(&std::env::temp_dir(), "mount");
        let usb = tmp.0.join("media/usb");
        fs::create_dir_all(&usb).unwrap();
        fs::write(usb.join("photo"), "x").unwrap();
        let p = places(&tmp.0, &[Path::new("/"), &fs::canonicalize(&usb).unwrap()]);
        for path in [&usb, &tmp.0.join("media")] {
            assert!(p.trash(path).is_err());
            assert!(p.delete(path).is_err());
        }
        let mut left = Leftovers::default();
        p.clear_folder(&tmp.0.join("media"), &[], &mut left);
        assert!(left.into_result().is_err());
        assert!(usb.join("photo").exists());
        p.delete(&usb.join("photo")).unwrap();
    }

    #[test]
    fn read_only_folders_are_deleted_for_good() {
        let tmp = TempDir::new(&std::env::temp_dir(), "ro");
        let p = places(&tmp.0, &[Path::new("/")]);
        let make = |name: &str| {
            let dir = tmp.0.join(name);
            fs::create_dir_all(dir.join("mod/inner")).unwrap();
            fs::write(dir.join("mod/inner/x"), "x").unwrap();
            for d in ["mod/inner", "mod"] {
                fs::set_permissions(dir.join(d), fs::Permissions::from_mode(0o555)).unwrap();
            }
            dir
        };
        p.delete(&make("cache")).unwrap();
        assert!(!tmp.0.join("cache").exists());

        p.trash(&make("cache")).unwrap();
        let mut left = Leftovers::default();
        p.empty(&mut left);
        left.into_result().unwrap();
        assert!(names(&p.home.files()).is_empty());
        assert!(names(&p.home.info()).is_empty());
    }

    #[test]
    fn emptying_a_busy_trash_spares_the_copy_and_its_info() {
        let tmp = TempDir::new(&std::env::temp_dir(), "busy");
        let p = places(&tmp.0, &[Path::new("/")]);
        p.home.ensure().unwrap();
        let source = tmp.0.join("doc");
        fs::write(&source, "only copy").unwrap();
        put(&p.home, &source, |src, dst| {
            fs::copy(src, dst)?;
            let mut left = Leftovers::default();
            p.empty(&mut left);
            assert!(left.into_result().is_err());
            assert_eq!(fs::read_to_string(dst).unwrap(), "only copy");
            assert_eq!(names(&p.home.info()), ["doc.trashinfo"]);
            // Concurrent transfers can still proceed.
            let _restore = try_lock(&p.home.files(), Access::Transfer)?;
            fs::remove_file(src)?;
            Ok(())
        })
        .unwrap();
        let mut left = Leftovers::default();
        p.empty(&mut left);
        left.into_result().unwrap();
        assert!(names(&p.home.files()).is_empty() && names(&p.home.info()).is_empty());
    }

    #[test]
    fn what_cannot_be_deleted_is_reported_and_stays_in_the_trash() {
        let tmp = TempDir::new(&std::env::temp_dir(), "left");
        let mut p = places(&tmp.0, &[Path::new("/")]);
        for name in ["free", "busy"] {
            fs::create_dir(tmp.0.join(name)).unwrap();
            p.trash(&tmp.0.join(name)).unwrap();
        }
        // Something that cannot go: here a mounted drive.
        let busy = fs::canonicalize(p.home.files().join("busy")).unwrap();
        p.mounts.push(Mount {
            point: busy.clone(),
            source: "/dev/x".into(),
            local: true,
        });
        let mut left = Leftovers::default();
        p.empty(&mut left);
        let err = left.into_result().unwrap_err();
        assert!(err.contains("busy"), "{err}");
        assert!(busy.exists());
        // Without its info file it would be invisible in VEXEL Files.
        assert_eq!(names(&p.home.info()), ["busy.trashinfo"]);
    }

    #[test]
    fn clearing_a_folder_never_follows_links() {
        let tmp = TempDir::new(&std::env::temp_dir(), "links");
        let p = places(&tmp.0, &[Path::new("/")]);
        let (cache, outside) = (tmp.0.join("cache"), tmp.0.join("outside"));
        fs::create_dir(&cache).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "important").unwrap();
        fs::write(cache.join("junk"), "1").unwrap();
        fs::write(cache.join("kept"), "1").unwrap();
        std::os::unix::fs::symlink(&outside, cache.join("link")).unwrap();
        let mut left = Leftovers::default();
        p.clear_folder(&cache, &["kept"], &mut left);
        p.clear_folder(&tmp.0.join("missing"), &[], &mut left);
        left.into_result().unwrap();
        assert_eq!(names(&cache), ["kept"]);
        assert!(outside.join("keep.txt").exists());

        // The folder itself is a link: untouched, and not reported as cleaned.
        let link = tmp.0.join("cache-link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let mut left = Leftovers::default();
        p.clear_folder(&link, &[], &mut left);
        assert!(left.into_result().is_err());

        // A trash that is a link on a USB stick is none.
        let usb = tmp.0.join("usb");
        fs::create_dir(&usb).unwrap();
        fs::create_dir(outside.join("files")).unwrap();
        fs::write(outside.join("files/mine"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, usb.join(format!(".Trash-{}", uid()))).unwrap();
        let p = places(&tmp.0, &[Path::new("/"), &usb]);
        p.empty(&mut Leftovers::default());
        assert!(outside.join("files/mine").exists());
        assert!(!outside.join("info").exists());

        // An info directory pointing elsewhere must not make cleanup remove other files.
        let trash = usb.join(format!(".Trash-{}", uid()));
        fs::remove_file(&trash).unwrap();
        fs::create_dir_all(trash.join("files")).unwrap();
        fs::write(outside.join("keep.trashinfo"), "important").unwrap();
        std::os::unix::fs::symlink(&outside, trash.join("info")).unwrap();
        p.empty(&mut Leftovers::default());
        assert!(outside.join("keep.trashinfo").exists());
    }
}
