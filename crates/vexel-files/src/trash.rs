//! Freedesktop trash (<https://specifications.freedesktop.org/trash-spec/latest/>):
//! home trash plus per-volume `$topdir/.Trash-$uid` directories, `.trashinfo`
//! metadata, restore, permanent deletion and emptying.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vexel_protocol::sys::trash::{check_layout, try_lock, Access};

use crate::fs_ops::{home_dir, unique_dest_path, FileEntry};

/// Moves an item to a free name (see [`crate::fileops::move_item`]).
pub type Mover<'a> = &'a mut dyn FnMut(&Path, &Path) -> io::Result<()>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashDir {
    pub files: PathBuf,
    pub info: PathBuf,
    /// Volume root for `$topdir/.Trash-$uid`; `None` for the home trash, whose
    /// `.trashinfo` paths are absolute.
    pub topdir: Option<PathBuf>,
}

impl TrashDir {
    fn at(base: PathBuf, topdir: Option<PathBuf>) -> Self {
        Self {
            files: base.join("files"),
            info: base.join("info"),
            topdir,
        }
    }

    fn info_file(&self, item_name: &OsStr) -> PathBuf {
        let mut name = item_name.to_owned();
        name.push(".trashinfo");
        self.info.join(name)
    }

    fn metadata_for(&self, name: &OsStr) -> Option<TrashInfo> {
        // A trash on another drive may contain broken metadata. Reading a FIFO
        // would hang a whole listing. A triply escaped PATH_MAX still fits easily.
        const LIMIT: u64 = 64 * 1024;
        let file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
            .open(self.info_file(name))
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return None;
        }
        let mut content = String::new();
        file.take(LIMIT + 1).read_to_string(&mut content).ok()?;
        if content.len() as u64 > LIMIT {
            return None;
        }
        parse_trashinfo(&content, self.topdir.as_deref())
    }

    fn ensure(&self) -> std::io::Result<()> {
        let base = self.files.parent().ok_or(io::ErrorKind::InvalidInput)?;
        check_layout(base, self.topdir.as_deref())?;
        let mut b = fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(&self.files)?;
        b.create(&self.info)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashInfo {
    pub orig: PathBuf,
    /// `YYYY-MM-DDThh:mm:ss` local time as stored.
    pub deleted: String,
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn home_trash() -> TrashDir {
    let data_home = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"));
    TrashDir::at(data_home.join("Trash"), None)
}

fn unescape_mount(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// Local file systems whose mounts do not name a device under `/dev/`.
const LOCAL_FS: [&str; 11] = [
    "tmpfs",
    "zfs",
    "btrfs",
    "bcachefs",
    "overlay",
    "ecryptfs",
    "fuse.gocryptfs",
    "fuse.cryfs",
    "fuse.encfs",
    "fuse.mergerfs",
    "fuse.bindfs",
];

/// Mount points that can have a trash of their own: local file systems. The rest (shares,
/// sshfs, unknown FUSE programs) could block every look into the trash when the other
/// side does not answer.
fn mount_points() -> Vec<PathBuf> {
    if cfg!(test) {
        // A test empties the trash: that must never be the real one of a drive.
        return Vec::new();
    }
    fs::read_to_string("/proc/mounts")
        .map(|m| parse_mounts(&m))
        .unwrap_or_default()
}

fn parse_mounts(mounts: &str) -> Vec<PathBuf> {
    mounts
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (dev, target, fstype) = (it.next()?, it.next()?, it.next()?);
            (dev.starts_with("/dev/") || LOCAL_FS.contains(&fstype))
                .then(|| PathBuf::from(unescape_mount(target)))
        })
        .collect()
}

/// Every trash directory that exists: the home trash first, then volume trashes.
pub fn all_trash_dirs() -> Vec<TrashDir> {
    let mut out = vec![home_trash()];
    let uid = uid();
    for top in mount_points() {
        let candidates = [
            top.join(".Trash").join(uid.to_string()),
            top.join(format!(".Trash-{uid}")),
        ];
        for base in candidates {
            if check_layout(&base, Some(&top)).is_ok() && base.join("files").is_dir() {
                let t = TrashDir::at(base, Some(top.clone()));
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
    }
    out
}

/// The UI offers permanent deletion here. A backup or a similarly named folder
/// inside a project must never activate the trash actions.
pub fn is_trash_files_dir(dir: &Path) -> bool {
    trash_for_files(dir).is_some()
}

pub fn trash_for_files(dir: &Path) -> Option<TrashDir> {
    if dir.file_name()? != "files" {
        return None;
    }
    let home = home_trash();
    if dir == home.files {
        return Some(home);
    }
    let base = dir.parent()?;
    let parent = base.parent()?;
    let uid = uid();
    let top = if base.ends_with(format!(".Trash-{uid}")) {
        parent
    } else if parent.ends_with(".Trash") && base.ends_with(uid.to_string()) {
        parent.parent()?
    } else {
        return None;
    };
    if !mount_points().iter().any(|m| m == top) {
        return None;
    }
    check_layout(base, Some(top)).ok()?;
    Some(TrashDir::at(base.to_owned(), Some(top.to_owned())))
}

/// The trash a top-level trashed item belongs to.
pub fn trash_of_item(item: &Path) -> Option<TrashDir> {
    let parent = item.parent()?;
    let trash = trash_for_files(parent)?;
    if trash.topdir.is_none() {
        check_layout(parent.parent()?, None).ok()?;
    }
    Some(trash)
}

fn percent_decode(s: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(
        crate::dnd::percent_decode_bytes(s.as_bytes()),
    ))
}

pub fn percent_encode(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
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

pub fn parse_trashinfo(content: &str, topdir: Option<&Path>) -> Option<TrashInfo> {
    let mut in_section = false;
    let (mut orig, mut deleted) = (None, String::new());
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[Trash Info]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(v) = line.strip_prefix("Path=") {
            let p = percent_decode(v);
            p.file_name()?;
            if p.as_os_str().as_encoded_bytes().contains(&0) {
                return None;
            }
            if let Some(top) = topdir {
                // Paths in volume metadata belong to that drive, even if they
                // were written as absolute paths by a different file manager.
                let relative = if p.is_absolute() {
                    p.strip_prefix(top).ok()?
                } else {
                    &p
                };
                if relative
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                {
                    return None;
                }
                orig = Some(top.join(relative));
            } else if p.is_absolute() {
                orig = Some(p);
            } else {
                return None;
            }
        } else if let Some(v) = line.strip_prefix("DeletionDate=") {
            deleted = v.to_string();
        }
    }
    Some(TrashInfo {
        orig: orig?,
        deleted,
    })
}

/// Metadata of a top-level trashed item (`<trash>/files/<name>`).
pub fn read_info(item: &Path) -> Option<TrashInfo> {
    let trash = trash_of_item(item)?;
    trash.metadata_for(item.file_name()?)
}

/// `DeletionDate` as shown in the list (`YYYY-MM-DD HH:MM`).
pub fn display_date(deleted: &str) -> String {
    let d = deleted.replace('T', " ");
    d.get(..16).map(str::to_string).unwrap_or(d)
}

/// `/home/u/Docs` -> `~/Docs`.
pub fn tilde(p: &Path) -> String {
    let home = home_dir();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// Parses `YYYY-MM-DDThh:mm:ss` (local time) into Unix seconds.
fn deletion_secs(d: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| d.get(r)?.parse::<i32>().ok();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = num(0..4)? - 1900;
    tm.tm_mon = num(5..7)? - 1;
    tm.tm_mday = num(8..10)?;
    tm.tm_hour = num(11..13)?;
    tm.tm_min = num(14..16)?;
    tm.tm_sec = num(17..19).unwrap_or(0);
    tm.tm_isdst = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    (t != -1).then_some(t as i64)
}

/// Shows where trashed items came from and when they were deleted (the date
/// replaces the modification time, so "sort by date" sorts by deletion).
pub fn annotate(entries: &mut [FileEntry], trashes: &[TrashDir]) {
    // Entries may come from several trashes (the trash view merges them all).
    for e in entries.iter_mut() {
        let Some(name) = e.path.file_name() else {
            continue;
        };
        let Some(parent) = e.path.parent() else {
            continue;
        };
        let Some(t) = trashes.iter().find(|t| t.files == parent) else {
            continue;
        };
        if let Some(info) = t.metadata_for(name) {
            let dir = info.orig.parent().map(tilde).unwrap_or_default();
            e.note = Some(vexel_i18n::tf("files.trash.from", &[("dir", &dir)]));
            e.modified_str = display_date(&info.deleted);
            if let Some(secs) = deletion_secs(&info.deleted) {
                e.modified_secs = secs;
            }
        }
    }
}

/// Number of items over all trash directories.
pub fn count() -> usize {
    all_trash_dirs()
        .iter()
        .filter_map(|t| fs::read_dir(&t.files).ok())
        .map(|rd| rd.count())
        .sum()
}

fn device_of(p: &Path) -> Option<u64> {
    fs::symlink_metadata(p).ok().map(|m| m.dev())
}

/// Topmost ancestor of `path` that is on the same device.
fn volume_root(path: &Path) -> Option<PathBuf> {
    let dev = device_of(path)?;
    let mut cur = path.parent()?.to_path_buf();
    loop {
        let Some(parent) = cur.parent() else {
            return Some(cur);
        };
        if device_of(parent) != Some(dev) {
            return Some(cur);
        }
        cur = parent.to_path_buf();
    }
}

/// `path` without links on the way (it may be one itself): they hide which drive it is on.
fn real_path(path: &Path) -> PathBuf {
    match (path.parent().map(fs::canonicalize), path.file_name()) {
        (Some(Ok(dir)), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    }
}

/// Trash to use for `path`: the home trash if it is on the same device, otherwise
/// the volume's `.Trash-$uid` (created on demand). Falls back to the home trash, also
/// where [`all_trash_dirs`] would not find the item again.
fn trash_for(path: &Path) -> TrashDir {
    let home = home_trash();
    let _ = home.ensure();
    let home_dev = device_of(&home.files);
    if device_of(path).is_none() || device_of(path) == home_dev {
        return home;
    }
    let Some(top) = volume_root(&real_path(path)).filter(|t| mount_points().contains(t)) else {
        return home;
    };
    let uid = uid();
    // Admin-provided `$topdir/.Trash` (sticky, not a symlink) first.
    let shared = top.join(".Trash");
    if let Ok(m) = fs::symlink_metadata(&shared) {
        if m.is_dir() && m.mode() & 0o1000 != 0 {
            let t = TrashDir::at(shared.join(uid.to_string()), Some(top.clone()));
            if t.ensure().is_ok() {
                return t;
            }
        }
    }
    let base = top.join(format!(".Trash-{uid}"));
    let t = TrashDir::at(base, Some(top));
    if t.ensure().is_ok() {
        t
    } else {
        home
    }
}

/// Longest item names to try: with `.trashinfo` they fill up the 255 bytes of most file
/// systems, or the 143 bytes of encrypted ones.
const MAX_NAMES: [usize; 2] = [255 - 10, 143 - 10];

/// Name of an item in the trash: `a.txt` -> `a.2.txt`, `dir` -> `dir.2` (n >= 1 gives
/// suffix n + 1), shortened to `max` bytes. The full name is in the `.trashinfo`.
fn item_name(base: &str, n: u32, max: usize) -> String {
    let (stem, ext) = match base.rfind('.') {
        // What follows a late dot in a long name is no extension.
        Some(i) if i > 0 && base.len() - i <= 32 => base.split_at(i),
        _ => (base, ""),
    };
    let number = if n == 0 {
        String::new()
    } else {
        format!(".{}", n + 1)
    };
    let mut keep = stem.len().min(max - number.len() - ext.len());
    while !stem.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{}{number}{ext}", &stem[..keep])
}

/// Reserves a free name for `base` in `t` through its info file (O_EXCL), as the spec
/// requires. Returns the item's place and the (empty) info file.
fn reserve_name(t: &TrashDir, base: &str) -> io::Result<(PathBuf, PathBuf)> {
    let mut limits = MAX_NAMES.into_iter();
    let mut max = limits.next().unwrap_or(255);
    let mut n = 0u32;
    loop {
        let name = item_name(base, n, max);
        let info_file = t.info_file(name.as_ref());
        let dst = t.files.join(&name);
        if fs::symlink_metadata(&dst).is_ok() {
            n += 1;
            continue;
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_file)
        {
            Ok(_) => return Ok((dst, info_file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => {
                max = limits.next().ok_or(e)?;
            }
            Err(e) => return Err(e),
        }
    }
}

fn now_local() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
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

/// Moves `path` into the matching trash and writes its `.trashinfo`.
/// Returns the item's new location.
pub fn trash(path: &Path, mv: Mover) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().map_err(|e| e.to_string())?.join(path)
    };
    if crate::fs_ops::is_mount_point(&path) {
        return Err(vexel_i18n::t("files.trash.err_mount_point"));
    }
    let t = trash_for(&path);
    t.ensure().map_err(|e| e.to_string())?;
    let _transfer = try_lock(&t.files, Access::Transfer).map_err(|e| e.to_string())?;
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;

    let (dst, info_file) = reserve_name(&t, &base).map_err(|e| e.to_string())?;
    let stored = match &t.topdir {
        Some(top) => {
            let real = real_path(&path);
            real.strip_prefix(top).unwrap_or(&path).to_path_buf()
        }
        None => path.clone(),
    };
    let info = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode(&stored),
        now_local()
    );
    if let Err(e) = fs::write(&info_file, &info) {
        let _ = fs::remove_file(&info_file);
        return Err(e.to_string());
    }
    if let Err(e) = mv(&path, &dst) {
        // Copied over but not deleted at its old place: that copy keeps its info.
        if fs::symlink_metadata(&dst).is_err() {
            let _ = fs::remove_file(&info_file);
        }
        return Err(vexel_i18n::tf(
            "files.trash.err_move",
            &[("error", &e.to_string())],
        ));
    }
    if fs::symlink_metadata(&info_file).is_err() {
        // The trash was emptied while a big item was still on its way.
        fs::write(&info_file, &info).map_err(|e| e.to_string())?;
    }
    Ok(dst)
}

/// Puts a trashed item back where it came from (a unique sibling name if that
/// place is taken; missing parent folders are recreated). Returns the new path.
pub fn restore(item: &Path, mv: Mover) -> Result<PathBuf, String> {
    let info = read_info(item).ok_or_else(|| vexel_i18n::t("files.trash.err_no_info"))?;
    restore_to(item, &info.orig, mv)
}

/// Moves `item` from a trash to `orig` and drops its `.trashinfo`.
pub fn restore_to(item: &Path, orig: &Path, mv: Mover) -> Result<PathBuf, String> {
    let files = item
        .parent()
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;
    let _transfer = try_lock(files, Access::Transfer).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(item).is_err() {
        return Err(vexel_i18n::tf(
            "files.status.path_not_found",
            &[("path", &item.display().to_string())],
        ));
    }
    let parent = orig
        .parent()
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let name = orig
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;
    let target = if fs::symlink_metadata(orig).is_ok() {
        unique_dest_path(parent, &name)
    } else {
        orig.to_path_buf()
    };
    let trash = trash_of_item(item);
    mv(item, &target).map_err(|e| format!("{name}: {e}"))?;
    if let (Some(t), Some(n)) = (trash, item.file_name()) {
        let _ = fs::remove_file(t.info_file(n));
    }
    Ok(target)
}

/// Removes the `.trashinfo` of an item that was deleted for good.
pub fn drop_info(item: &Path) {
    if let (Some(t), Some(n)) = (trash_of_item(item), item.file_name()) {
        let _ = fs::remove_file(t.info_file(n));
    }
}

/// Empties every trash directory, deleting each item with `rm`; stops when that is
/// interrupted (cancelled). Returns the number of removed items and the first error,
/// if any.
pub fn empty_all(rm: &mut dyn FnMut(&Path) -> io::Result<()>) -> (usize, Option<String>) {
    let mut removed = 0;
    let mut first_err = None;
    for t in all_trash_dirs() {
        if let Some(base) = t.files.parent() {
            if let Err(e) = check_layout(base, t.topdir.as_deref()) {
                first_err.get_or_insert_with(|| e.to_string());
                continue;
            }
        }
        let _empty = match try_lock(&t.files, Access::Empty) {
            Ok(lock) => lock,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                first_err.get_or_insert_with(|| e.to_string());
                continue;
            }
        };
        if let Ok(rd) = fs::read_dir(&t.files) {
            for e in rd.flatten() {
                if crate::fileops::is_partial_in_use(&e.file_name().to_string_lossy()) {
                    // Still on its way from another drive: its source is deleted once it
                    // is here, so nothing of it may be missing then.
                    continue;
                }
                match rm(&e.path()) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                        return (removed, first_err)
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => {
                        first_err.get_or_insert_with(|| err.to_string());
                    }
                }
            }
        }
        if let Ok(rd) = fs::read_dir(&t.info) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_none_or(|ext| ext != "trashinfo") {
                    continue;
                }
                let stem = p.file_stem().map(|s| s.to_os_string());
                let orphan = stem.is_some_and(|s| {
                    fs::symlink_metadata(t.files.join(s))
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                });
                if orphan {
                    let _ = fs::remove_file(p);
                }
            }
        }
        let _ = fs::remove_file(t.files.parent().unwrap_or(&t.files).join("directorysizes"));
    }
    (removed, first_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_info_absolute_and_relative() {
        let c = "[Trash Info]\nPath=/home/u/a%20b.txt\nDeletionDate=2026-12-16T19:30:01\n";
        let i = parse_trashinfo(c, None).unwrap();
        assert_eq!(i.orig, PathBuf::from("/home/u/a b.txt"));
        assert_eq!(display_date(&i.deleted), "2026-12-16 19:30");

        let c = "[Trash Info]\nPath=docs/%C3%BC.md\nDeletionDate=x\n";
        let i = parse_trashinfo(c, Some(Path::new("/media/usb"))).unwrap();
        assert_eq!(i.orig, PathBuf::from("/media/usb/docs/ü.md"));

        assert!(parse_trashinfo("[Other]\nPath=/x\n", None).is_none());
        assert!(parse_trashinfo("[Trash Info]\nPath=relative\n", None).is_none());
        let top = Some(Path::new("/media/usb"));
        for path in ["", "../out", "a/%2e%2e/file", "/home/a", "a%00b"] {
            assert!(parse_trashinfo(&format!("[Trash Info]\nPath={path}\n"), top).is_none());
        }
        assert!(parse_trashinfo("[Trash Info]\nPath=/media/usb/file\n", top).is_some());
        assert_eq!(percent_encode(Path::new("/a b/ü")), "/a%20b/%C3%BC");
    }

    #[test]
    fn metadata_uses_raw_names_and_skips_links_fifos_and_large_files() {
        use std::os::unix::ffi::OsStrExt;
        let base = std::env::temp_dir().join(format!("vexel-trash-meta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let t = TrashDir::at(base.clone(), None);
        t.ensure().unwrap();
        let name = OsStr::from_bytes(b"note\xff");
        let info = t.info_file(name);
        fs::write(&info, "[Trash Info]\nPath=/a%FF\n").unwrap();
        assert_eq!(
            t.metadata_for(name).unwrap().orig.as_os_str().as_bytes(),
            b"/a\xff"
        );
        let alias = OsStr::new("alias");
        std::os::unix::fs::symlink(&info, t.info_file(alias)).unwrap();
        assert!(t.metadata_for(alias).is_none());
        fs::OpenOptions::new()
            .write(true)
            .open(&info)
            .unwrap()
            .set_len(1 << 20)
            .unwrap();
        assert!(t.metadata_for(name).is_none());
        fs::remove_file(&info).unwrap();
        let bytes = std::ffi::CString::new(info.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(bytes.as_ptr(), 0o600) }, 0);
        assert!(t.metadata_for(name).is_none());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_copy_of_a_trash_is_an_ordinary_folder() {
        let base = Path::new("/backups/images");
        for dir in [
            base.join(".Trash-photos/files"),
            base.join(".Trash/others/files"),
            base.join(format!(".Trash-{}/files", uid())),
            base.join(format!(".Trash/{}/files", uid())),
        ] {
            assert!(!is_trash_files_dir(&dir));
            assert!(trash_of_item(&dir.join("note")).is_none());
        }
    }

    #[test]
    fn local_drives_have_a_trash_of_their_own() {
        let mounts = "\
/dev/nvme0n1p2 / ext4 rw 0 0
proc /proc proc rw 0 0
tmpfs /tmp tmpfs rw 0 0
tank/data /srv/my\\040data zfs rw 0 0
/dev/sdb1 /run/media/u/STICK fuseblk rw 0 0
/home/u/.crypt /home/u/crypt fuse.gocryptfs rw 0 0
me@host:/ /home/u/host fuse.sshfs rw 0 0
gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0
nas:/x /mnt/x nfs4 rw 0 0
//nas/y /mnt/y cifs rw 0 0
broken
";
        let expected = [
            "/",
            "/tmp",
            "/srv/my data",
            "/run/media/u/STICK",
            "/home/u/crypt",
        ];
        assert_eq!(parse_mounts(mounts), expected.map(PathBuf::from));
    }

    #[test]
    fn a_link_on_the_way_does_not_hide_the_drive() {
        let shm = Path::new("/dev/shm");
        let id = std::process::id();
        let tmp = std::env::temp_dir().join(format!("vexel-trash-link-{id}"));
        let drive = shm.join(format!("vexel-trash-link-{id}"));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        if device_of(shm) == device_of(&tmp) || fs::create_dir(&drive).is_err() {
            return; // no second drive here
        }
        fs::write(drive.join("film"), "").unwrap();
        std::os::unix::fs::symlink(&drive, tmp.join("films")).unwrap();
        let real = real_path(&tmp.join("films/film"));
        assert_eq!(real, drive.join("film"));
        // In a sandbox /dev/shm may be a directory on the /dev tmpfs.
        let root = if device_of(shm) == device_of(Path::new("/dev")) {
            Path::new("/dev")
        } else {
            shm
        };
        assert_eq!(volume_root(&real).as_deref(), Some(root));
        // The link itself is on the first drive.
        let link = real_path(&tmp.join("films"));
        assert_ne!(volume_root(&link).as_deref(), Some(root));
        let _ = fs::remove_dir_all(&drive);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn long_names_are_shortened_in_the_trash() {
        assert_eq!(item_name("a.txt", 0, 245), "a.txt");
        assert_eq!(item_name("a.txt", 1, 245), "a.2.txt");
        assert_eq!(item_name("dir", 2, 245), "dir.3");
        assert_eq!(item_name(".bashrc", 1, 245), ".bashrc.2");
        let long = format!("{}.pdf", "ü".repeat(125));
        for n in [0, 1, 5000] {
            for max in MAX_NAMES {
                let name = item_name(&long, n, max);
                assert!(name.len() <= max && name.len() > max - 3, "{name}");
                assert!(name.ends_with(".pdf"));
            }
        }
        assert_eq!(
            item_name(&format!("a.{}", "b".repeat(250)), 0, 245).len(),
            245
        );
    }

    #[test]
    fn a_name_is_reserved_or_the_real_error_reported() {
        let base = std::env::temp_dir().join(format!("vexel-trash-name-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let t = TrashDir::at(base.clone(), None);
        // No trash there (as with a full or read-only disk): not "invalid file name".
        let err = reserve_name(&t, "a.txt").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        t.ensure().unwrap();
        let long = format!("{}.pdf", "ü".repeat(125));
        let (first, info) = reserve_name(&t, &long).unwrap();
        assert!(info.exists());
        // Taken by an info file, and by an item (a dead link) without one.
        let (second, _) = reserve_name(&t, &long).unwrap();
        assert_ne!(first, second);
        std::os::unix::fs::symlink("/nowhere", t.files.join("link")).unwrap();
        let (link, _) = reserve_name(&t, "link").unwrap();
        assert_eq!(link, t.files.join("link.2"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_trash_made_by_somebody_else_is_not_used() {
        let top = std::env::temp_dir().join(format!("vexel-trash-own-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(top.join("mine")).unwrap();
        // A link is not a trash of ours, wherever it leads.
        std::os::unix::fs::symlink("/", top.join("link")).unwrap();
        assert!(check_layout(&top.join("mine"), Some(&top)).is_ok());
        assert!(check_layout(&top.join("link"), Some(&top)).is_err());
        fs::set_permissions(&top, std::os::unix::fs::PermissionsExt::from_mode(0o1777)).unwrap();
        assert!(check_layout(&top.join("mine"), Some(&top)).is_ok());
        assert!(check_layout(&top.join("link"), Some(&top)).is_err());
        let outside = top.join("documents");
        fs::create_dir(&outside).unwrap();
        let base = top.join("mine");
        let t = TrashDir::at(base.clone(), Some(top.clone()));
        for dir in ["files", "info"] {
            std::os::unix::fs::symlink(&outside, base.join(dir)).unwrap();
            assert!(t.ensure().is_err());
            fs::remove_file(base.join(dir)).unwrap();
        }
        let shared = top.join(".Trash");
        fs::create_dir(&shared).unwrap();
        let user = shared.join(uid().to_string());
        assert!(check_layout(&user, Some(&top)).is_err());
        fs::set_permissions(
            &shared,
            std::os::unix::fs::PermissionsExt::from_mode(0o1777),
        )
        .unwrap();
        assert!(check_layout(&user, Some(&top)).is_ok());
        std::os::unix::fs::symlink(&outside, &user).unwrap();
        let t = TrashDir::at(user, Some(top.clone()));
        assert!(t.ensure().is_err());
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&top);
    }

    #[test]
    fn trash_restore_and_empty() {
        let base = std::env::temp_dir().join(format!("vexel-trash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("data/sub")).unwrap();
        // Run against a private XDG_DATA_HOME (tests in this module only).
        std::env::set_var("XDG_DATA_HOME", base.join("share"));
        assert_eq!(all_trash_dirs(), [home_trash()]);
        let mut ctx = crate::fileops::test_task_ctx(std::sync::mpsc::channel().0);
        let mut mv = |a: &Path, b: &Path| crate::fileops::move_item(a, b, &mut ctx);
        let mut trash = |p: &Path| super::trash(p, &mut mv);
        let mut ctx2 = crate::fileops::test_task_ctx(std::sync::mpsc::channel().0);
        let mut mv2 = |a: &Path, b: &Path| crate::fileops::move_item(a, b, &mut ctx2);
        let mut restore = |p: &Path| super::restore(p, &mut mv2);
        let mut ctx3 = crate::fileops::test_task_ctx(std::sync::mpsc::channel().0);
        let f = base.join("data/sub/a.txt");
        fs::write(&f, "x").unwrap();
        let t1 = trash(&f).unwrap();
        fs::write(&f, "y").unwrap();
        let t2 = trash(&f).unwrap();
        assert_ne!(t1, t2);
        assert!(is_trash_files_dir(t1.parent().unwrap()));
        assert_eq!(read_info(&t1).unwrap().orig, f);
        assert_eq!(count(), 2);

        // Disk is transferring another item, then emptying the same trash.
        let transfer = try_lock(&home_trash().files, Access::Transfer).unwrap();
        let result = empty_all(&mut |_| panic!("cannot empty a busy trash"));
        assert_eq!(result, (0, Some(vexel_i18n::t("files.trash.err_busy"))));
        drop(transfer);
        let empty = try_lock(&home_trash().files, Access::Empty).unwrap();
        assert!(restore(&t1).is_err());
        assert_eq!(read_info(&t1).unwrap().orig, f);
        drop(empty);

        // Restoring into a deleted parent recreates it.
        fs::remove_dir_all(base.join("data/sub")).unwrap();
        assert_eq!(restore(&t1).unwrap(), f);
        assert_eq!(fs::read_to_string(&f).unwrap(), "x");
        // Taken place -> unique sibling.
        let r2 = restore(&t2).unwrap();
        assert_ne!(r2, f);
        assert_eq!(fs::read_to_string(&r2).unwrap(), "y");

        // A name that has no room for ".trashinfo" comes back in full.
        let long = base.join("data").join(format!("{}.pdf", "ü".repeat(125)));
        fs::write(&long, "z").unwrap();
        let t3 = trash(&long).unwrap();
        assert_eq!(restore(&t3).unwrap(), long);
        fs::remove_file(&long).unwrap();

        trash(&f).unwrap();
        trash(&r2).unwrap();
        // A read-only folder (a copy from /nix/store) must not stay in the trash forever.
        let ro = base.join("data/ro");
        fs::create_dir_all(ro.join("inner")).unwrap();
        fs::write(ro.join("inner/x"), "x").unwrap();
        for d in [ro.join("inner"), ro.clone()] {
            fs::set_permissions(d, std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();
        }
        // A read-only folder can be trashed and restored (it keeps its mode) ...
        let t3 = trash(&ro).expect("read-only folder goes to the trash");
        assert_eq!(fs::metadata(&t3).unwrap().mode() & 0o777, 0o555);
        assert_eq!(restore(&t3).unwrap(), ro);
        assert_eq!(fs::metadata(&ro).unwrap().mode() & 0o777, 0o555);
        // ... and deleted from the trash for good.
        let t3 = trash(&ro).unwrap();
        let res = crate::tasks::delete(std::slice::from_ref(&t3), &mut ctx3);
        assert!(res.errors.is_empty(), "{:?}", res.errors);
        assert!(read_info(&t3).is_none());
        assert!(!t3.exists());
        let res = crate::tasks::empty_trash(&mut ctx3);
        assert_eq!((res.count, res.errors.len()), (2, 0));
        assert_eq!(count(), 0);
        assert_eq!(fs::read_dir(home_trash().info).unwrap().count(), 0);

        // A folder that is just being copied here stays, the rest of a crash goes.
        let files = home_trash().files;
        let pid = std::process::id();
        let coming = files.join(format!(".big.{pid:x}-1-0.part"));
        let dead = files.join(".old.fffffffe-1-0.part");
        for d in [&coming, &dead] {
            fs::create_dir(d).unwrap();
        }
        let res = crate::tasks::empty_trash(&mut ctx3);
        assert_eq!((res.count, res.errors.len()), (1, 0));
        assert!(coming.exists() && !dead.exists());
        let _ = fs::remove_dir_all(&base);
    }
}
