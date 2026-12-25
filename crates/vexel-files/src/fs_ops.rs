use std::env;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::names::{cmp_folded, fold};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Size,
    Kind,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    Code,
    Config,
    Text,
    Image,
    AudioVideo,
    Archive,
    Binary,
    File,
}

impl EntryKind {
    pub fn badge(self) -> &'static str {
        match self {
            EntryKind::Dir => "DIR",
            EntryKind::Code => "SRC",
            EntryKind::Config => "CFG",
            EntryKind::Text => "TXT",
            EntryKind::Image => "IMG",
            EntryKind::AudioVideo => "MED",
            EntryKind::Archive => "ARC",
            EntryKind::Binary => "BIN",
            EntryKind::File => "FIL",
        }
    }

    pub fn label(self) -> String {
        match self {
            EntryKind::Dir => vexel_i18n::t("files.kind.dir"),
            EntryKind::Code => vexel_i18n::t("files.kind.code"),
            EntryKind::Config => vexel_i18n::t("files.kind.config"),
            EntryKind::Text => vexel_i18n::t("files.kind.text"),
            EntryKind::Image => vexel_i18n::t("files.kind.image"),
            EntryKind::AudioVideo => vexel_i18n::t("files.kind.media"),
            EntryKind::Archive => vexel_i18n::t("files.kind.archive"),
            EntryKind::Binary => vexel_i18n::t("files.kind.binary"),
            EntryKind::File => vexel_i18n::t("files.kind.file"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified_secs: i64,
    pub modified_str: String,
    pub kind: EntryKind,
    pub ext_badge: String,
    /// Secondary text after the name (e.g. original folder of a trashed item).
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceKind {
    Standard,
    Trash,
    Bookmark {
        missing: bool,
    },
    /// Index into the app's UDisks2 volume list.
    Drive {
        idx: usize,
        mounted: bool,
        can_eject: bool,
    },
}

impl PlaceKind {
    /// Sidebar group (a thin divider separates groups).
    pub fn group(self) -> u8 {
        match self {
            PlaceKind::Standard | PlaceKind::Trash => 0,
            PlaceKind::Bookmark { .. } => 1,
            PlaceKind::Drive { .. } => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SidebarPlace {
    pub label: String,
    pub badge: String,
    pub path: PathBuf,
    pub kind: PlaceKind,
    /// Small right-aligned text (item count, size, ...).
    pub detail: Option<String>,
}

impl SidebarPlace {
    pub fn new(label: String, badge: &str, path: PathBuf) -> Self {
        Self {
            label,
            badge: badge.into(),
            path,
            kind: PlaceKind::Standard,
            detail: None,
        }
    }
}

pub fn home_dir() -> PathBuf {
    env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn discover_sidebar_places() -> Vec<SidebarPlace> {
    let home = home_dir();
    let mut places = vec![SidebarPlace::new(
        vexel_i18n::t("files.place_home"),
        "HM",
        home.clone(),
    )];

    let candidates: &[(&str, &str, &[&str])] = &[
        ("files.place_desktop", "DK", &["Desktop", "Schreibtisch"]),
        ("files.place_documents", "DO", &["Documents", "Dokumente"]),
        ("files.place_downloads", "DL", &["Downloads"]),
        ("files.place_pictures", "IM", &["Pictures", "Bilder"]),
        ("files.place_code", "CD", &["Code", "Projects", "src"]),
    ];
    for &(label_key, badge, names) in candidates {
        for name in names {
            let p = home.join(name);
            if p.is_dir() {
                places.push(SidebarPlace::new(vexel_i18n::t(label_key), badge, p));
                break;
            }
        }
    }

    places.push(SidebarPlace::new(
        vexel_i18n::t("files.place_root"),
        "/",
        PathBuf::from("/"),
    ));

    let trash_files = crate::trash::home_trash().files;
    let _ = fs::create_dir_all(&trash_files);
    let n = crate::trash::count();
    places.push(SidebarPlace {
        kind: PlaceKind::Trash,
        detail: (n > 0).then(|| n.to_string()),
        ..SidebarPlace::new(vexel_i18n::t("files.place_trash"), "TR", trash_files)
    });

    // Discover mounted removable / external drives from /proc/mounts
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let mut parts = line.split_whitespace();
            let dev = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");
            if !dev.starts_with("/dev/") {
                continue;
            }
            if target.starts_with("/media/")
                || target.starts_with("/run/media/")
                || target.starts_with("/mnt/")
            {
                let p = PathBuf::from(target.replace("\\040", " "));
                if p.is_dir() && !places.iter().any(|x| x.path == p) {
                    let lbl = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| target.to_string());
                    places.push(SidebarPlace::new(lbl, "DR", p));
                }
            }
        }
    }

    places
}

pub fn classify_entry(name: &str, is_dir: bool, is_exec: bool) -> (EntryKind, String) {
    if is_dir {
        return (EntryKind::Dir, "DIR".into());
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let kind = match ext.as_str() {
        "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "java"
        | "sh" | "bash" | "zsh" | "nix" | "lua" | "zig" | "html" | "css" => EntryKind::Code,
        "toml" | "kdl" | "yaml" | "yml" | "json" | "ini" | "conf" | "cfg" | "env" => {
            EntryKind::Config
        }
        "md" | "txt" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "csv" | "log" => EntryKind::Text,
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "avif" => {
            EntryKind::Image
        }
        "mp4" | "mkv" | "webm" | "mov" | "mp3" | "flac" | "ogg" | "wav" | "opus" => {
            EntryKind::AudioVideo
        }
        "zip" | "tar" | "gz" | "xz" | "zst" | "bz2" | "lz4" | "7z" | "rar" | "iso" | "cab"
        | "cpio" | "tgz" | "txz" | "tbz2" | "tzst" | "deb" | "rpm" => EntryKind::Archive,
        _ if is_exec => EntryKind::Binary,
        _ => EntryKind::File,
    };

    let badge = if !ext.is_empty() && ext.len() <= 3 {
        ext.to_ascii_uppercase()
    } else {
        kind.badge().to_string()
    };
    (kind, badge)
}

/// Convenience wrapper (scan + filter + sort), used by tests.
#[cfg(test)]
pub fn read_directory(
    dir: &Path,
    show_hidden: bool,
    filter: &str,
    sort_col: SortColumn,
    sort_asc: bool,
) -> Result<Vec<FileEntry>, String> {
    let all = scan_directory(dir)?;
    Ok(filter_and_sort_entries(
        &all,
        show_hidden,
        filter,
        sort_col,
        sort_asc,
    ))
}

/// Reads every entry of `dir` (including hidden ones), unsorted and unfiltered.
///
/// Uses the `d_type` from `readdir` to detect symlinks and issues exactly one `stat` per
/// entry (`lstat` for regular entries, a following `stat` only for symlinks). Hidden-file,
/// filter and sort changes are then applied in memory via [`filter_and_sort_entries`]
/// without touching the filesystem again.
pub fn scan_directory(dir: &Path) -> Result<Vec<FileEntry>, String> {
    let rd = fs::read_dir(dir).map_err(|e| {
        vexel_i18n::tf(
            "ux.files_cannot_read",
            &[
                ("path", &dir.display().to_string()),
                ("err", &e.to_string()),
            ],
        )
    })?;
    let mut entries = Vec::new();

    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        let path = item.path();
        let is_symlink = item.file_type().map(|t| t.is_symlink()).unwrap_or(false);
        // DirEntry::metadata() is an lstat (no extra path resolution); only symlinks need
        // a second, following stat to show their target's size/kind.
        let meta = if is_symlink {
            fs::metadata(&path).ok().or_else(|| item.metadata().ok())
        } else {
            item.metadata().ok()
        };
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };

        #[cfg(unix)]
        let is_exec = {
            use std::os::unix::fs::PermissionsExt;
            !is_dir
                && meta
                    .as_ref()
                    .map(|m| (m.permissions().mode() & 0o111) != 0)
                    .unwrap_or(false)
        };
        #[cfg(not(unix))]
        let is_exec = false;

        let modified_secs = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let modified_str = format_timestamp(modified_secs);
        let (kind, ext_badge) = classify_entry(&name, is_dir, is_exec);

        entries.push(FileEntry {
            name,
            path,
            is_dir,
            is_hidden,
            is_symlink,
            size,
            modified_secs,
            modified_str,
            kind,
            ext_badge,
            note: None,
        });
    }
    Ok(entries)
}

/// A listing entry for one path (search results, recent files); `name` is what the
/// list shows, e.g. a path relative to the search root.
pub fn entry_for_path(path: &Path, name: String) -> Option<FileEntry> {
    let lmeta = fs::symlink_metadata(path).ok()?;
    let is_symlink = lmeta.file_type().is_symlink();
    let meta = if is_symlink {
        fs::metadata(path).unwrap_or(lmeta)
    } else {
        lmeta
    };
    let is_dir = meta.is_dir();
    let is_exec = !is_dir && meta.permissions().mode() & 0o111 != 0;
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (kind, ext_badge) = classify_entry(&base, is_dir, is_exec);
    Some(FileEntry {
        name,
        path: path.to_path_buf(),
        is_dir,
        is_hidden: base.starts_with('.'),
        is_symlink,
        size: if is_dir { 0 } else { meta.len() },
        modified_secs,
        modified_str: format_timestamp(modified_secs),
        kind,
        ext_badge,
        note: None,
    })
}

/// Applies hidden-file visibility, the name filter and the sort order to a scanned listing.
pub fn filter_and_sort_entries(
    all: &[FileEntry],
    show_hidden: bool,
    filter: &str,
    sort_col: SortColumn,
    sort_asc: bool,
) -> Vec<FileEntry> {
    let needle = fold(filter.trim());
    let mut entries: Vec<(String, &FileEntry)> = all
        .iter()
        .filter(|e| show_hidden || !e.is_hidden)
        .map(|e| (fold(&e.name), e))
        .filter(|(key, _)| key.contains(&needle))
        .collect();

    entries.sort_by(|(key_a, a), (key_b, b)| {
        // Directories always grouped before files (Windows Explorer / Power-User convention)
        match (a.is_dir, b.is_dir) {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        let by_name = || cmp_folded(key_a, key_b).then_with(|| a.name.cmp(&b.name));
        let ord = match sort_col {
            SortColumn::Name => by_name(),
            SortColumn::Size => a.size.cmp(&b.size).then_with(by_name),
            SortColumn::Kind => a.ext_badge.cmp(&b.ext_badge).then_with(by_name),
            SortColumn::Modified => a.modified_secs.cmp(&b.modified_secs).then_with(by_name),
        };
        if sort_asc {
            ord
        } else {
            ord.reverse()
        }
    });

    entries.into_iter().map(|(_, e)| e.clone()).collect()
}

pub fn format_size(bytes: u64) -> String {
    vexel_i18n::format_bytes(bytes)
}

pub fn format_timestamp(epoch_secs: i64) -> String {
    if epoch_secs <= 0 {
        return "—".to_string();
    }
    let t = epoch_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    vexel_i18n::format_datetime(
        tm.tm_year + 1900,
        (tm.tm_mon + 1).max(1) as u32,
        tm.tm_mday.max(1) as u32,
        tm.tm_hour.max(0) as u32,
        tm.tm_min.max(0) as u32,
    )
}

pub fn free_space_bytes(path: &Path) -> Option<u64> {
    let c = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statvfs(c.as_ptr(), &mut stat) };
    if ret == 0 {
        Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    } else {
        None
    }
}

/// `name` split where a ` (n)` goes: before the extension, and before the whole
/// double extension for compressed tars (`a.tar.gz` → `a (1).tar.gz`, so it is still
/// recognised as an archive).
pub(crate) fn split_for_suffix(name: &str) -> (String, String) {
    let lower = name.to_lowercase();
    for double in [
        ".tar.gz",
        ".tar.xz",
        ".tar.zst",
        ".tar.bz2",
        ".tar.lz",
        ".tar.lzma",
    ] {
        if lower.len() > double.len() && lower.ends_with(double) {
            let at = name.len() - double.len();
            if name.is_char_boundary(at) {
                return (name[..at].to_string(), name[at..].to_string());
            }
        }
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    let ext = Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (stem, ext)
}

pub fn unique_dest_path(dest_dir: &Path, name: &str) -> PathBuf {
    unique_sibling(dest_dir, name, true)
}

pub fn unique_dir_path(dest_dir: &Path, name: &str) -> PathBuf {
    unique_sibling(dest_dir, name, false)
}

/// Keep both, even when adding a suffix would exceed the destination's name
/// limit. A dangling symlink also occupies its name.
fn unique_sibling(dest_dir: &Path, name: &str, keep_ext: bool) -> PathBuf {
    let candidate = dest_dir.join(name);
    let too_long = match fs::symlink_metadata(&candidate) {
        Err(e) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => true,
        Err(_) => return candidate,
        Ok(_) => false,
    };
    let max = CString::new(dest_dir.as_os_str().as_encoded_bytes())
        .ok()
        .and_then(|path| {
            // SAFETY: path is a NUL-terminated directory name.
            usize::try_from(unsafe { libc::pathconf(path.as_ptr(), libc::_PC_NAME_MAX) }).ok()
        })
        .filter(|&max| max > 0)
        .unwrap_or(255);
    let (stem, ext) = if keep_ext {
        split_for_suffix(name)
    } else {
        (name.to_owned(), String::new())
    };
    let suffixed = |suffix: &str| {
        // A very long dotted tail is part of the name, not an extension.
        let (stem, ext) = if ext.len() + suffix.len() + 4 > max {
            (name, "")
        } else {
            (stem.as_str(), ext.as_str())
        };
        let end = stem.floor_char_boundary(max.saturating_sub(suffix.len() + ext.len()));
        dest_dir.join(format!("{}{suffix}{ext}", &stem[..end]))
    };
    let first = if too_long { 0 } else { 1 };
    for i in first..10_000 {
        let next = if i == 0 {
            suffixed("")
        } else {
            suffixed(&format!(" ({i})"))
        };
        if fs::symlink_metadata(&next).is_err() {
            return next;
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    suffixed(&format!("_{ts}"))
}

const MAX_COPY_DEPTH: usize = 128;

/// Copies a non-regular, non-directory entry: FIFOs are recreated; sockets and
/// device nodes are an error (they cannot be copied as data, and a move must
/// then keep its source).
pub fn copy_special_node(src: &Path, dst: &Path, meta: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if !meta.file_type().is_fifo() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            vexel_i18n::tf(
                "files.err.special_file",
                &[("name", &src.display().to_string())],
            ),
        ));
    }
    let c = CString::new(dst.as_os_str().as_bytes())?;
    let mode = meta.permissions().mode() & 0o7777;
    if unsafe { libc::mkfifo(c.as_ptr(), mode as libc::mode_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Renames `src` to `dst` but never replaces an existing `dst` (`renameat2` with
/// `RENAME_NOREPLACE`; filesystems without it get an exists check first).
/// A case-only rename on a case-insensitive filesystem (same file) is allowed.
pub fn rename_noreplace(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let c_src = CString::new(src.as_os_str().as_bytes())?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())?;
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
    let same_file = || match (fs::symlink_metadata(src), fs::symlink_metadata(dst)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    };
    match err.raw_os_error() {
        Some(libc::EEXIST) if same_file() => fs::rename(src, dst),
        // Some FUSE and network filesystems do not support the flag.
        Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => {
            if fs::symlink_metadata(dst).is_ok() && !same_file() {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            fs::rename(src, dst)
        }
        _ => Err(err),
    }
}

/// A bind mount can have the same device as its parent, and a regular btrfs
/// subvolume a different one. Ask the kernel whether this is a mount root.
pub fn is_mount_point(path: &Path) -> bool {
    if let Ok(name) = CString::new(path.as_os_str().as_encoded_bytes()) {
        const ROOT: u64 = libc::STATX_ATTR_MOUNT_ROOT as u64;
        // SAFETY: name is NUL-terminated and stat is writable for the whole call.
        let mut stat: libc::statx = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::statx(
                libc::AT_FDCWD,
                name.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT | libc::AT_STATX_DONT_SYNC,
                libc::STATX_TYPE,
                &mut stat,
            )
        };
        if rc == 0 && stat.stx_attributes_mask & ROOT != 0 {
            return stat.stx_attributes & ROOT != 0;
        }
    }
    // Older kernels. Do not follow a link to a mount point.
    fs::symlink_metadata(path).is_ok_and(|m| !m.is_symlink()) && has_mount(path, false)
}

fn has_mount(path: &Path, descendants: bool) -> bool {
    let (Ok(info), Ok(canon)) = (fs::read("/proc/self/mountinfo"), fs::canonicalize(path)) else {
        return true; // cannot tell: stay on the safe side
    };
    info.split(|b| *b == b'\n')
        .filter_map(|l| l.split(|b| *b == b' ').nth(4))
        .any(|mp| {
            let mount = unescape_octal(mp);
            let mount = Path::new(&mount);
            mount == canon || (descendants && mount.starts_with(&canon))
        })
}

/// `\040`-style escapes of /proc mount tables.
fn unescape_octal(b: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1] <= b'3'
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    std::ffi::OsString::from_vec(out)
}

/// [`rename_noreplace`] that also moves read-only folders of ours. A folder can only
/// move to another parent if it is writable itself (its `..` entry changes), so one of
/// ours (a copy from /nix/store, Go's module cache) is made writable for the move and
/// gets its mode back.
pub fn rename_dir_aware(src: &Path, dst: &Path) -> io::Result<()> {
    match rename_noreplace(src, dst) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let Some(mode) = make_own_dir_writable(src) else {
                return Err(e);
            };
            let res = rename_noreplace(src, dst);
            let _ = set_mode(if res.is_ok() { dst } else { src }, mode);
            res
        }
        other => other,
    }
}

/// Makes `dir` writable for us if it is a read-only folder of ours; returns its mode
/// from before, to be put back with [`set_mode`].
pub fn make_own_dir_writable(dir: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let mode = fs::symlink_metadata(dir)
        .ok()
        .filter(|m| m.is_dir() && m.mode() & 0o200 == 0 && m.uid() == unsafe { libc::geteuid() })
        .map(|m| m.mode() & 0o7777)?;
    set_mode(dir, mode | 0o200).ok()?;
    Some(mode)
}

pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// `fs::remove_dir_all` that also gets rid of trees with read-only folders (copies
/// from /nix/store, Go's module cache, some extracted archives). Nothing can be
/// unlinked from a folder without write permission, so on a permission error the
/// folders of the tree are made writable for the owner and the removal is tried
/// once more. Symlinks are never followed.
pub fn remove_dir_all_force(path: &Path) -> io::Result<()> {
    // remove_dir_all crosses mount boundaries. This also covers the deep-tree
    // fallback used once the per-directory deletion reaches its open-file cap.
    if fs::symlink_metadata(path)?.is_dir() && has_mount(path, true) {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            vexel_i18n::t("files.err.mount_point_delete"),
        ));
    }
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_dirs_writable(path, 0);
            fs::remove_dir_all(path)
        }
        other => other,
    }
}

fn make_dirs_writable(dir: &Path, depth: usize) {
    if depth >= MAX_COPY_DEPTH {
        return;
    }
    // symlink_metadata: a link to a folder is no folder here.
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode & 0o700 != 0o700 {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700));
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            make_dirs_writable(&e.path(), depth + 1);
        }
    }
}

/// A VEXEL binary next to the running executable (dev builds), else from `PATH`.
pub fn sibling_binary(name: &str) -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Opens `path` with the default application of its MIME type. Returns the app name.
///
/// Without a matching desktop entry (e.g. a dev system without VEXEL's .desktop files)
/// images go to vexel-view, text to vexel-edit and the rest to `xdg-open`.
pub fn open_with_default_app(path: &Path) -> Result<String, String> {
    let db = crate::mime::MimeDb::global();
    let mime = db.type_for_path(path);
    if let Some(app) = crate::mime::default_app(&mime) {
        crate::mime::launch(app, &[path.to_path_buf()])?;
        return Ok(app.name.clone());
    }
    let chain = db.with_parents(&mime);
    let fallback = if mime.starts_with("image/") {
        Some("vexel-view")
    } else if chain.iter().any(|m| m == crate::mime::TEXT_PLAIN) {
        Some("vexel-edit")
    } else {
        None
    };
    if let Some(bin) = fallback {
        if spawn_detached(Command::new(sibling_binary(bin)).arg(path)).is_ok() {
            return Ok(bin.to_string());
        }
    }
    spawn_detached(Command::new("xdg-open").arg(path))
        .map(|_| "xdg-open".to_string())
        .map_err(|e| e.to_string())
}

/// Starts an app that outlives this window: no stdin/stdout (in picker mode the
/// portal reads our stdout until it closes, so a terminal started from the picker
/// would hold up the answer), its own process group (the portal kills the picker's
/// group on Close) and a thread that reaps it (no zombies while we keep running).
pub fn spawn_detached(cmd: &mut Command) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .process_group(0)
        .spawn()?;
    let _ = std::thread::Builder::new()
        .name("vexel-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

pub fn open_in_editor(path: &Path) -> bool {
    spawn_detached(Command::new(sibling_binary("vexel-edit")).arg(path)).is_ok()
}

pub fn open_terminal_in(dir: &Path) {
    if spawn_detached(
        Command::new(sibling_binary("vexel-term")).args(["--cwd", &dir.to_string_lossy()]),
    )
    .is_ok()
    {
        return;
    }
    let _ = spawn_detached(Command::new("foot").current_dir(dir));
}

pub fn is_archive_path(path: &Path) -> bool {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tzst")
        || lower.ends_with(".tar.lz4")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".iso")
        || lower.ends_with(".cab")
        || lower.ends_with(".cpio")
        || crate::unpack::is_volume_path(path)
}

fn archive_folder_stem(path: &Path) -> String {
    let name = crate::unpack::strip_volume(
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("extracted"),
    );
    let name = name.as_str();
    let lower = name.to_ascii_lowercase();
    for suffix in [
        ".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tar.lz4", ".tgz", ".txz", ".tbz2", ".tzst",
        ".zip", ".tar", ".7z", ".rar", ".iso", ".cab", ".cpio",
    ] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return name[..name.len() - suffix.len()].to_string();
        }
    }
    format!("{name}_extracted")
}

fn create_extract_staging_dir(dest_dir: &Path) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    for attempt in 0..64u32 {
        let cand = dest_dir.join(format!(".vexel-extract-{pid}-{nanos}-{attempt}"));
        if !cand.exists() {
            fs::create_dir(&cand).map_err(|e| {
                vexel_i18n::tf("files.err.dest_folder", &[("error", &e.to_string())])
            })?;
            return Ok(cand);
        }
    }
    Err(vexel_i18n::t("files.err.temp_extract_failed"))
}

fn clear_dir_contents(dir: &Path) {
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let _ = remove_dir_all_force(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

/// For a program that failed without saying why.
pub fn exit_text(status: std::process::ExitStatus) -> String {
    match status.code() {
        Some(c) => vexel_i18n::tf("files.err.exit_code", &[("code", &c.to_string())]),
        None => vexel_i18n::t("files.err.killed"),
    }
}

enum ToolAttempt {
    Ok,
    NotFound,
    Failed(String),
    Cancelled,
}

/// Runs one extractor; kills it when `cancel` turns true.
fn run_extract_cmd(mut cmd: Command, cancel: &dyn Fn() -> bool) -> ToolAttempt {
    use std::io::Read;
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return ToolAttempt::NotFound,
        Err(e) => {
            return ToolAttempt::Failed(vexel_i18n::tf(
                "files.err.extract_failed",
                &[("error", &e.to_string())],
            ))
        }
    };
    // Read stderr on the side: a chatty tool must not block on a full pipe.
    let mut pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {}
            Err(e) => break Err(e),
        }
        if cancel() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return ToolAttempt::Cancelled;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    };
    let stderr_bytes = reader.join().unwrap_or_default();
    match status {
        Ok(st) if st.success() => ToolAttempt::Ok,
        Ok(st) => {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let detail = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            let short = if detail.is_empty() {
                exit_text(st)
            } else {
                detail.chars().take(90).collect()
            };
            ToolAttempt::Failed(vexel_i18n::tf(
                "files.err.extract_failed",
                &[("error", &short)],
            ))
        }
        Err(e) => ToolAttempt::Failed(vexel_i18n::tf(
            "files.err.extract_failed",
            &[("error", &e.to_string())],
        )),
    }
}

fn build_extract_commands(archive: &Path, staging_dir: &Path) -> Vec<Command> {
    let lower = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let mk_tar = || {
        let mut c = Command::new("tar");
        c.args([
            "--force-local",
            "--no-same-owner",
            "--no-same-permissions",
            "-xf",
        ])
        .arg(archive)
        .arg("-C")
        .arg(staging_dir);
        c
    };
    let mk_bsdtar = || {
        let mut c = Command::new("bsdtar");
        c.args(["--no-same-owner", "--no-same-permissions", "-xf"])
            .arg(archive)
            .arg("-C")
            .arg(staging_dir);
        c
    };
    let mk_7z = |bin: &str| {
        let mut c = Command::new(bin);
        c.arg("x")
            .arg("-y")
            .arg("-bd")
            .arg("-p")
            .arg(format!("-o{}", staging_dir.display()))
            .arg("--")
            .arg(archive);
        c
    };
    let mk_unzip = || {
        let mut c = Command::new("unzip");
        c.args(["-q", "-o", "--"])
            .arg(archive)
            .arg("-d")
            .arg(staging_dir);
        c
    };
    let mk_unrar = || {
        let mut c = Command::new("unrar");
        c.args(["x", "-o+", "-inul", "-p-", "--"])
            .arg(archive)
            .arg(format!("{}/", staging_dir.display()));
        c
    };

    if lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tzst")
        || lower.ends_with(".tar.lz4")
    {
        vec![mk_tar(), mk_bsdtar()]
    } else if lower.ends_with(".zip") {
        vec![mk_bsdtar(), mk_7z("7zz"), mk_7z("7z"), mk_unzip()]
    } else if lower.ends_with(".rar") {
        vec![mk_7z("7zz"), mk_7z("7z"), mk_bsdtar(), mk_unrar()]
    } else {
        // .7z, .iso, .cab, .cpio
        vec![mk_7z("7zz"), mk_7z("7z"), mk_bsdtar()]
    }
}

#[cfg(test)]
pub fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    extract_archive_with(archive, dest_dir, &|| false)
}

/// Smart-extracts an archive into `dest_dir`:
/// - Extracts into a hidden staging directory on the same filesystem.
/// - If the archive contains a single top-level directory (ignoring macOS `__MACOSX`),
///   moves that directory directly into `dest_dir` (no `foo/foo/` double-nesting).
/// - Otherwise renames the staging directory to `<archive_stem>` (no tarbomb clutter).
/// - Existing folders are never overwritten (`unique_dir_path`).
/// - A later volume of a multi-volume set (`x.part2.rar`) extracts through the first.
/// - Stops (and cleans up) once `cancel` returns true.
pub fn extract_archive_with(
    archive: &Path,
    dest_dir: &Path,
    cancel: &dyn Fn() -> bool,
) -> Result<PathBuf, String> {
    if !archive.is_file() {
        return Err(vexel_i18n::t("files.err.archive_gone"));
    }
    let head = crate::unpack::volume_head(archive).ok_or_else(|| {
        vexel_i18n::tf(
            "files.unpack.first_volume_missing",
            &[(
                "name",
                &archive.file_name().unwrap_or_default().to_string_lossy(),
            )],
        )
    })?;
    let archive = head.as_path();
    let staging_dir = create_extract_staging_dir(dest_dir)?;

    let mut succeeded = false;
    let mut first_failure: Option<String> = None;

    for cmd in build_extract_commands(archive, &staging_dir) {
        match run_extract_cmd(cmd, cancel) {
            ToolAttempt::Ok => {
                succeeded = true;
                break;
            }
            ToolAttempt::Cancelled => {
                let _ = remove_dir_all_force(&staging_dir);
                return Err(vexel_i18n::t("files.compress.cancelled"));
            }
            ToolAttempt::NotFound => {}
            ToolAttempt::Failed(msg) => {
                if first_failure.is_none() {
                    first_failure = Some(msg);
                }
                clear_dir_contents(&staging_dir);
            }
        }
    }

    // No tool for zip at all: use the built-in extractor.
    if !succeeded
        && first_failure.is_none()
        && archive
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".zip")
    {
        match crate::archive::extract_zip(archive, &staging_dir) {
            Ok(()) => succeeded = true,
            Err(e) => first_failure = Some(e),
        }
    }

    if !succeeded {
        let _ = remove_dir_all_force(&staging_dir);
        return Err(first_failure.unwrap_or_else(|| vexel_i18n::t("files.err.no_extract_tool")));
    }

    let entries: Vec<fs::DirEntry> = fs::read_dir(&staging_dir)
        .map_err(|e| {
            let _ = remove_dir_all_force(&staging_dir);
            vexel_i18n::tf("files.err.extract_failed", &[("error", &e.to_string())])
        })?
        .flatten()
        .collect();

    if entries.is_empty() {
        let _ = remove_dir_all_force(&staging_dir);
        return Err(vexel_i18n::t("files.err.archive_empty"));
    }

    // Ignore macOS metadata folder when deciding if there is a single real top-level directory
    let significant: Vec<&fs::DirEntry> = entries
        .iter()
        .filter(|e| e.file_name().to_str() != Some("__MACOSX"))
        .collect();

    if significant.len() == 1 {
        let only = significant[0];
        let only_path = only.path();
        let is_real_dir = fs::symlink_metadata(&only_path)
            .map(|m| !m.file_type().is_symlink() && m.is_dir())
            .unwrap_or(false);
        if is_real_dir {
            let folder_name = only.file_name().to_string_lossy().into_owned();
            let final_dest = unique_dir_path(dest_dir, &folder_name);
            return match rename_dir_aware(&only_path, &final_dest) {
                Ok(()) => {
                    let _ = remove_dir_all_force(&staging_dir);
                    Ok(final_dest)
                }
                Err(e) => {
                    let _ = remove_dir_all_force(&staging_dir);
                    Err(vexel_i18n::tf(
                        "files.err.extract_place",
                        &[("error", &e.to_string())],
                    ))
                }
            };
        }
    }

    let stem = archive_folder_stem(archive);
    let final_dest = unique_dir_path(dest_dir, &stem);
    match rename_noreplace(&staging_dir, &final_dest) {
        Ok(()) => Ok(final_dest),
        Err(e) => {
            let _ = remove_dir_all_force(&staging_dir);
            Err(vexel_i18n::tf(
                "files.err.extract_place",
                &[("error", &e.to_string())],
            ))
        }
    }
}

/// Compresses a file or directory `src` into `<name>.tar.gz` inside `dest_dir`
/// (the app uses [`crate::archive`]; this stays for the extract round-trip test).
#[cfg(test)]
pub fn compress_to_tar_gz(src: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    let name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_source"))?;
    let parent = src.parent().unwrap_or_else(|| Path::new("."));
    let out_file = unique_dest_path(dest_dir, &format!("{name}.tar.gz"));

    let status = Command::new("tar")
        .args(["--force-local", "-czf"])
        .arg(&out_file)
        .arg("-C")
        .arg(parent)
        .arg("--")
        .arg(name)
        .status()
        .map_err(|e| e.to_string())?;

    if status.success() {
        Ok(out_file)
    } else {
        let _ = fs::remove_file(&out_file);
        Err(exit_text(status))
    }
}

/// What a search below a folder found.
#[derive(Debug, Default)]
pub struct SearchHits {
    pub entries: Vec<FileEntry>,
    /// There are more hits than asked for.
    pub more: bool,
    /// Build folders were left out (see [`is_build_dir`]).
    pub skipped: bool,
}

/// Folders full of generated files, whose contents the search leaves out: installed
/// packages, git's own data and everything a build tool marks as a cache (such as
/// Cargo's `target`).
fn is_build_dir(name: &str, path: &Path) -> bool {
    matches!(name, ".git" | "node_modules") || (name == "target" && has_cache_tag(path))
}

fn has_cache_tag(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join("CACHEDIR.TAG")).is_ok()
}

/// Searches file and folder names below `root`, however deep. Nearby folders come first,
/// so the first `max_results` hits are the closest ones. Stops early once `cancel` is set
/// (new input or the search was closed).
pub fn search_recursive(
    root: &Path,
    query: &str,
    show_hidden: bool,
    max_results: usize,
    cancel: &std::sync::atomic::AtomicBool,
) -> SearchHits {
    use std::sync::atomic::Ordering;
    let mut found = SearchHits::default();
    let q = fold(query.trim());
    if q.is_empty() {
        return found;
    }
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    'dirs: while let Some(dir) = queue.pop_front() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break 'dirs;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if fold(&name).contains(&q) {
                if found.entries.len() >= max_results {
                    found.more = true;
                    break 'dirs;
                }
                let shown = path.strip_prefix(root).unwrap_or(&path);
                // Only hits need a stat.
                found
                    .entries
                    .extend(entry_for_path(&path, shown.to_string_lossy().into_owned()));
            }
            // The type comes with readdir on most filesystems. Links are not followed.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if is_build_dir(&name, &path) {
                    found.skipped = true;
                } else if path != Path::new("/proc") && path != Path::new("/sys") {
                    queue.push_back(path);
                }
            }
        }
    }
    found.entries = filter_and_sort_entries(&found.entries, true, "", SortColumn::Name, true);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_and_classifies_files() {
        assert_eq!(format_size(512), "512 B");
        // With the decimal separator of the language.
        let five = vexel_i18n::format_decimal(5.0, 1);
        assert_eq!(format_size(5 * 1024 * 1024), format!("{five} MiB"));
        assert_eq!(
            classify_entry("main.rs", false, false),
            (EntryKind::Code, "RS".into())
        );
        assert_eq!(
            classify_entry("vexel.kdl", false, false),
            (EntryKind::Config, "KDL".into())
        );
        assert_eq!(
            classify_entry("src", true, false),
            (EntryKind::Dir, "DIR".into())
        );
    }

    #[test]
    fn mount_roots_include_bind_mounts_but_not_links_to_them() {
        assert!(is_mount_point(Path::new("/")));
        assert!(is_mount_point(Path::new("/proc")));
        assert_eq!(
            unescape_octal(b"a\\040b\xff").as_encoded_bytes(),
            b"a b\xff"
        );
        let tmp = fs::canonicalize(env::temp_dir()).unwrap();
        // In a sandbox /tmp itself may be a bind mount of the root filesystem.
        assert_eq!(is_mount_point(&tmp), has_mount(&tmp, false));
        let dir = tmp.join(format!("vexel-files-mount-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let link = dir.join("proc");
        std::os::unix::fs::symlink("/proc", &link).unwrap();
        assert!(!is_mount_point(&dir));
        assert!(!is_mount_point(&link));
        assert!(!has_mount(&dir, true));
        remove_dir_all_force(&dir).unwrap();
    }

    #[test]
    fn keep_both_and_extraction_fit_long_names_without_splitting_characters() {
        let dir = env::temp_dir().join(format!("vexel-files-long-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let name = format!("{}.tar.gz", "ü".repeat(124));
        fs::write(dir.join(&name), "first").unwrap();
        for i in 1..=2 {
            let next = unique_dest_path(&dir, &name);
            assert!(next.to_str().unwrap().ends_with(&format!(" ({i}).tar.gz")));
            fs::File::create_new(next).unwrap();
        }
        let folder = unique_dir_path(&dir, &name);
        assert!(folder.to_str().unwrap().ends_with(" (1)"));
        fs::create_dir(folder).unwrap();
        let long_ext = format!("a.{}", "x".repeat(253));
        fs::write(dir.join(&long_ext), "keep").unwrap();
        fs::File::create_new(unique_dest_path(&dir, &long_ext)).unwrap();
        let oversized = format!("{}.zip", "ą".repeat(160));
        let next = unique_dest_path(&dir, &oversized);
        assert_eq!(next.extension().unwrap(), "zip");
        fs::File::create_new(next).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_with_umlauts_sort_and_are_found() {
        let tmp = env::temp_dir().join(format!("vexel-files-umlauts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        // "Übung" with a separate accent, as a Mac writes it.
        for n in [
            "Zebra",
            "Ärzte",
            "Bild 10",
            "Übersicht",
            "Apfel",
            "Bild 2",
            "U\u{308}bung",
        ] {
            fs::write(tmp.join(n), "").unwrap();
        }
        let list = |filter: &str| -> Vec<String> {
            read_directory(&tmp, true, filter, SortColumn::Name, true)
                .unwrap()
                .into_iter()
                .map(|e| e.name)
                .collect()
        };
        assert_eq!(
            list(""),
            [
                "Apfel",
                "Ärzte",
                "Bild 2",
                "Bild 10",
                "Übersicht",
                "U\u{308}bung",
                "Zebra"
            ]
        );
        assert_eq!(list("übersicht"), ["Übersicht"]);
        assert_eq!(list(" üb"), ["Übersicht", "U\u{308}bung"]);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let hits = search_recursive(&tmp, "ärzte", false, 10, &cancel);
        assert_eq!(hits.entries.len(), 1);
        assert_eq!(hits.entries[0].name, "Ärzte");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn search_goes_deep_and_says_what_it_left_out() {
        let tmp = env::temp_dir().join(format!("vexel-files-deep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let deep = tmp.join("1/2/3/4/5/6/7/8/9/10");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("needle.txt"), "").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let search = |max| search_recursive(&tmp, "needle", false, max, &cancel);
        let hits = search(300);
        assert_eq!(hits.entries.len(), 1);
        assert_eq!(hits.entries[0].name, "1/2/3/4/5/6/7/8/9/10/needle.txt");
        assert!(!hits.more && !hits.skipped);

        // A folder of one's own called "target" is searched, a build folder is not.
        fs::create_dir_all(tmp.join("target")).unwrap();
        fs::write(tmp.join("target/needle.pdf"), "").unwrap();
        assert_eq!(search(300).entries.len(), 2);
        fs::write(tmp.join("target/CACHEDIR.TAG"), "").unwrap();
        let hits = search(300);
        assert_eq!(hits.entries.len(), 1);
        assert!(hits.skipped);

        for i in 0..5 {
            fs::write(tmp.join(format!("needle{i}")), "").unwrap();
        }
        assert!(!search(6).more);
        let hits = search(5);
        assert!(hits.more);
        // The nearest ones.
        assert!(hits.entries.iter().all(|e| !e.name.contains('/')));
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(search(5).entries.is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deletes_trees_with_read_only_folders() {
        let tmp = env::temp_dir().join(format!("vexel-files-rodel-{}", std::process::id()));
        let _ = remove_dir_all_force(&tmp);
        let outside = tmp.join("outside");
        let tree = tmp.join("tree");
        fs::create_dir_all(tree.join("a/b")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(tree.join("a/b/f"), "x").unwrap();
        fs::write(outside.join("keep"), "x").unwrap();
        // A link out of the tree: its target must stay as it is.
        std::os::unix::fs::symlink(&outside, tree.join("a/link")).unwrap();
        let ro = fs::Permissions::from_mode(0o555);
        fs::set_permissions(&outside, ro.clone()).unwrap();
        fs::set_permissions(tree.join("a/b"), ro.clone()).unwrap();
        fs::set_permissions(tree.join("a"), ro).unwrap();

        remove_dir_all_force(&tree).expect("read-only folders are deleted too");
        assert!(!tree.exists());
        assert!(outside.join("keep").is_file());
        let mode = fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o555, "the link target was not touched");
        let _ = fs::set_permissions(&outside, fs::Permissions::from_mode(0o755));
        let _ = remove_dir_all_force(&tmp);
    }

    #[test]
    fn reads_current_workspace_directory_dirs_first() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let list =
            read_directory(&root, false, "", SortColumn::Name, true).expect("read workspace");
        assert!(!list.is_empty());
        assert!(list[0].is_dir);
        assert!(list.iter().any(|e| e.name == "Cargo.toml"));
    }

    #[test]
    fn extracts_an_archive_whose_only_folder_is_read_only() {
        let tmp = env::temp_dir().join(format!("vexel-files-roextract-{}", std::process::id()));
        let _ = remove_dir_all_force(&tmp);
        let dir = tmp.join("src/pkg");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f"), "x").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let archive = compress_to_tar_gz(&dir, &tmp).unwrap();
        let out = extract_archive(&archive, &tmp).unwrap();
        assert_eq!(out, tmp.join("pkg"));
        assert_eq!(fs::read_to_string(out.join("f")).unwrap(), "x");
        let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o555);
        remove_dir_all_force(&tmp).unwrap();
    }

    #[test]
    fn archive_roundtrip_and_recursive_search_work() {
        assert!(is_archive_path(Path::new("backup.tar.gz")));
        assert!(is_archive_path(Path::new("bundle.ZIP")));
        assert!(!is_archive_path(Path::new("notes.txt")));

        let tmp = env::temp_dir().join(format!("vexel-files-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let sub = tmp.join("alpha/beta");
        fs::create_dir_all(&sub).unwrap();
        let sample = sub.join("needle_report.txt");
        fs::write(&sample, "hello archive").unwrap();

        // Recursive search finds nested file
        let found = search_recursive(
            &tmp,
            "needle",
            false,
            20,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .entries;
        assert_eq!(found.len(), 1);
        assert!(found[0].name.ends_with("needle_report.txt"));

        // Compress + extract roundtrip (single loose file -> wrapped in archive-name folder)
        let archive = compress_to_tar_gz(&sample, &tmp).expect("tar.gz compress");
        assert!(archive.is_file());
        let extracted = extract_archive(&archive, &tmp).expect("tar.gz extract");
        assert!(extracted.join("needle_report.txt").is_file());

        // Smart-Extract: archive with a single top-level folder -> unwraps directly (no alpha/alpha/)
        let dir_archive =
            compress_to_tar_gz(&tmp.join("alpha"), &tmp).expect("dir tar.gz compress");
        let unwrap_dest = tmp.join("unwrap_here");
        fs::create_dir_all(&unwrap_dest).unwrap();
        let unwrapped = extract_archive(&dir_archive, &unwrap_dest).expect("smart unwrap");
        assert_eq!(unwrapped, unwrap_dest.join("alpha"));
        assert!(unwrapped.join("beta/needle_report.txt").is_file());

        // Second extract into same dir does not overwrite existing folder
        let unwrapped2 = extract_archive(&dir_archive, &unwrap_dest).expect("smart unwrap unique");
        assert_eq!(unwrapped2, unwrap_dest.join("alpha (1)"));
        assert!(unwrapped2.join("beta/needle_report.txt").is_file());

        // Smart-Extract: archive with multiple loose files -> wrapped into archive stem folder
        let multi_src = tmp.join("multi_src");
        fs::create_dir_all(&multi_src).unwrap();
        fs::write(multi_src.join("a.txt"), "a").unwrap();
        fs::write(multi_src.join("b.txt"), "b").unwrap();
        let multi_tar = tmp.join("bundle.tar.gz");
        let status = Command::new("tar")
            .args(["-czf"])
            .arg(&multi_tar)
            .arg("-C")
            .arg(&multi_src)
            .args(["a.txt", "b.txt"])
            .status()
            .unwrap();
        assert!(status.success());
        let multi_out = extract_archive(&multi_tar, &unwrap_dest).expect("multi-file wrap");
        assert_eq!(multi_out, unwrap_dest.join("bundle"));
        assert!(multi_out.join("a.txt").is_file());
        assert!(multi_out.join("b.txt").is_file());

        // Smart-Extract: .zip and .7z (when bsdtar / 7zz are available in PATH)
        let zip_file = tmp.join("pkg.zip");
        if Command::new("bsdtar")
            .args(["-a", "-cf"])
            .arg(&zip_file)
            .arg("-C")
            .arg(&tmp)
            .arg("alpha")
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            let zip_dest = tmp.join("zip_out");
            fs::create_dir_all(&zip_dest).unwrap();
            let out = extract_archive(&zip_file, &zip_dest).expect("zip smart extract");
            assert_eq!(out, zip_dest.join("alpha"));
            assert!(out.join("beta/needle_report.txt").is_file());
        }

        let sz_file = tmp.join("bundle7z.7z");
        if Command::new("7zz")
            .args(["a", "-bd"])
            .arg(&sz_file)
            .arg(multi_src.join("a.txt"))
            .arg(multi_src.join("b.txt"))
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            let sz_dest = tmp.join("sz_out");
            fs::create_dir_all(&sz_dest).unwrap();
            let out = extract_archive(&sz_file, &sz_dest).expect("7z smart extract");
            assert_eq!(out, sz_dest.join("bundle7z"));
            assert!(out.join("a.txt").is_file());
            assert!(out.join("b.txt").is_file());
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
