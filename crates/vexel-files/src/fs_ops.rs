use std::env;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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
}

#[derive(Debug, Clone)]
pub struct SidebarPlace {
    pub label: String,
    pub badge: String,
    pub path: PathBuf,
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
    let mut places = vec![SidebarPlace {
        label: vexel_i18n::t("files.place_home"),
        badge: "HM".into(),
        path: home.clone(),
    }];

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
                places.push(SidebarPlace {
                    label: vexel_i18n::t(label_key),
                    badge: badge.into(),
                    path: p,
                });
                break;
            }
        }
    }

    places.push(SidebarPlace {
        label: vexel_i18n::t("files.place_root"),
        badge: "/".into(),
        path: PathBuf::from("/"),
    });

    // Add Freedesktop Trash folder if present
    if let Ok(home) = env::var("HOME") {
        let trash_files = PathBuf::from(&home).join(".local/share/Trash/files");
        if trash_files.is_dir() {
            places.push(SidebarPlace {
                label: "Trash".into(),
                badge: "TR".into(),
                path: trash_files,
            });
        }
    }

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
                    places.push(SidebarPlace {
                        label: lbl,
                        badge: "DR".into(),
                        path: p,
                    });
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
        });
    }
    Ok(entries)
}

/// ASCII case-insensitive ordering without allocating lowercase copies
/// (same result as comparing `to_ascii_lowercase()` strings).
fn cmp_name_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

/// ASCII case-insensitive substring test; `needle_lower` must already be lowercase.
fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

/// Applies hidden-file visibility, the name filter and the sort order to a scanned listing.
pub fn filter_and_sort_entries(
    all: &[FileEntry],
    show_hidden: bool,
    filter: &str,
    sort_col: SortColumn,
    sort_asc: bool,
) -> Vec<FileEntry> {
    let filter_lower = filter.trim().to_ascii_lowercase();
    let mut entries: Vec<FileEntry> = all
        .iter()
        .filter(|e| show_hidden || !e.is_hidden)
        .filter(|e| filter_lower.is_empty() || contains_ci(&e.name, &filter_lower))
        .cloned()
        .collect();

    entries.sort_by(|a, b| {
        // Directories always grouped before files (Windows Explorer / Power-User convention)
        match (a.is_dir, b.is_dir) {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        let ord = match sort_col {
            SortColumn::Name => cmp_name_ci(&a.name, &b.name),
            SortColumn::Size => a
                .size
                .cmp(&b.size)
                .then_with(|| cmp_name_ci(&a.name, &b.name)),
            SortColumn::Kind => a
                .ext_badge
                .cmp(&b.ext_badge)
                .then_with(|| cmp_name_ci(&a.name, &b.name)),
            SortColumn::Modified => a
                .modified_secs
                .cmp(&b.modified_secs)
                .then_with(|| cmp_name_ci(&a.name, &b.name)),
        };
        if sort_asc {
            ord
        } else {
            ord.reverse()
        }
    });

    entries
}

pub fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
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

pub fn unique_dest_path(dest_dir: &Path, name: &str) -> PathBuf {
    let candidate = dest_dir.join(name);
    if fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    let ext = Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for i in 1..10_000 {
        let next = dest_dir.join(format!("{stem} ({i}){ext}"));
        if fs::symlink_metadata(&next).is_err() {
            return next;
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dest_dir.join(format!("{stem}_{ts}{ext}"))
}

const MAX_COPY_DEPTH: usize = 128;

fn copy_recursive_inner(src: &Path, dst: &Path, depth: usize) -> io::Result<()> {
    if depth >= MAX_COPY_DEPTH {
        return Err(io::Error::other("maximum directory copy depth exceeded"));
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, dst)?;
        }
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive_inner(&entry.path(), &dst.join(entry.file_name()), depth + 1)?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        if let Ok(canon_src) = fs::canonicalize(src) {
            let dst_parent_canon = dst
                .parent()
                .and_then(|p| fs::canonicalize(p).ok())
                .map(|p| match dst.file_name() {
                    Some(name) => p.join(name),
                    None => p,
                });
            let dst_canon = fs::canonicalize(dst).ok().or(dst_parent_canon);
            if let Some(d) = dst_canon {
                if d == canon_src || d.starts_with(&canon_src) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot copy a directory into itself",
                    ));
                }
            }
        }
    }
    copy_recursive_inner(src, dst, 0)
}

pub fn move_entry(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    // Cross-filesystem fallback: copy + delete (never follow symlinks!)
    let meta = fs::symlink_metadata(src)?;
    copy_recursive(src, dst)?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(src)?;
    } else {
        fs::remove_file(src)?;
    }
    Ok(())
}

fn encode_trash_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Moves a file or directory safely to the Freedesktop Trash (`$XDG_DATA_HOME/Trash`).
pub fn move_to_trash(path: &Path) -> Result<PathBuf, String> {
    let data_home = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"));
    let files_dir = data_home.join("Trash/files");
    let info_dir = data_home.join("Trash/info");
    fs::create_dir_all(&files_dir).map_err(|e| format!("Trash-Ordner Fehler: {e}"))?;
    fs::create_dir_all(&info_dir).map_err(|e| format!("Trash-Info Fehler: {e}"))?;

    let base_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;
    let dst = unique_dest_path(&files_dir, &base_name);
    let trash_name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(base_name);

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let t = now_secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    let del_date = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    let info_content = format!(
        "[Trash Info]\nPath={}\nDeletionDate={del_date}\n",
        encode_trash_path(path)
    );
    let info_file = info_dir.join(format!("{trash_name}.trashinfo"));
    let _ = fs::write(&info_file, info_content);

    if let Err(e) = move_entry(path, &dst) {
        let _ = fs::remove_file(&info_file);
        return Err(format!("Konnte nicht in Papierkorb verschieben: {e}"));
    }
    Ok(dst)
}

/// Restores a previously trashed item back to its original path (or a unique sibling if occupied)
/// and removes the corresponding `.trashinfo` metadata file.
pub fn restore_from_trash(trash_path: &Path, orig_path: &Path) -> Result<PathBuf, String> {
    if !trash_path.exists() {
        return Err(vexel_i18n::tf(
            "files.status.path_not_found",
            &[("path", &trash_path.display().to_string())],
        ));
    }
    let parent = orig_path
        .parent()
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;
    let name = orig_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| vexel_i18n::t("files.err.invalid_filename"))?;
    let target = if orig_path.exists() {
        unique_dest_path(parent, &name)
    } else {
        orig_path.to_path_buf()
    };
    move_entry(trash_path, &target)
        .map_err(|e| vexel_i18n::tf("files.status.error", &[("error", &e.to_string())]))?;

    if let Some(trash_name) = trash_path.file_name().and_then(|n| n.to_str()) {
        let data_home = env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".local/share"));
        let info_file = data_home
            .join("Trash/info")
            .join(format!("{trash_name}.trashinfo"));
        let _ = fs::remove_file(info_file);
    }
    Ok(target)
}

/// Permanently deletes a file or directory (useful on SMB/NFS shares to avoid copying to local Trash).
pub fn permanent_delete(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| vexel_i18n::tf("files.err.delete_failed", &[("error", &e.to_string())]))?;
    if meta.is_dir() {
        fs::remove_dir_all(path).map_err(|e| {
            vexel_i18n::tf("files.err.delete_dir_failed", &[("error", &e.to_string())])
        })
    } else {
        fs::remove_file(path).map_err(|e| {
            vexel_i18n::tf("files.err.delete_file_failed", &[("error", &e.to_string())])
        })
    }
}

pub fn open_with_default_app(path: &Path) {
    let is_raster_img = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff"
            )
        })
        .unwrap_or(false);

    if is_raster_img {
        let resolved = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("vexel-view")))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("vexel-view"));
        if Command::new(&resolved).arg(path).spawn().is_ok() {
            return;
        }
    }

    let is_text_code = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "rs" | "nix"
                    | "toml"
                    | "kdl"
                    | "json"
                    | "jsonc"
                    | "md"
                    | "markdown"
                    | "txt"
                    | "log"
                    | "sh"
                    | "bash"
                    | "zsh"
                    | "py"
                    | "js"
                    | "jsx"
                    | "ts"
                    | "tsx"
                    | "c"
                    | "h"
                    | "cpp"
                    | "hpp"
                    | "go"
                    | "css"
                    | "scss"
                    | "html"
                    | "xml"
                    | "yaml"
                    | "yml"
                    | "conf"
                    | "ini"
                    | "cfg"
                    | "env"
            )
        })
        .unwrap_or(false);

    if is_text_code {
        let resolved = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("vexel-edit")))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("vexel-edit"));
        if Command::new(&resolved).arg(path).spawn().is_ok() {
            return;
        }
    }

    let _ = Command::new("xdg-open").arg(path).spawn();
}

pub fn open_in_editor(path: &Path) -> bool {
    let resolved = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-edit")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("vexel-edit"));
    Command::new(&resolved).arg(path).spawn().is_ok()
}

pub fn open_terminal_in(dir: &Path) {
    let resolved = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-term")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("vexel-term"));

    if Command::new(&resolved)
        .args(["--cwd", &dir.to_string_lossy()])
        .spawn()
        .is_ok()
    {
        return;
    }
    let _ = Command::new("foot").current_dir(dir).spawn();
}

pub fn unique_dir_path(dest_dir: &Path, name: &str) -> PathBuf {
    let candidate = dest_dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    for i in 1..1000 {
        let next = dest_dir.join(format!("{name} ({i})"));
        if !next.exists() {
            return next;
        }
    }
    dest_dir.join(format!("{name}_extracted"))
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
}

fn archive_folder_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("extracted");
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
            fs::create_dir(&cand).map_err(|e| format!("Zielordner-Fehler: {e}"))?;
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
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

enum ToolAttempt {
    Ok,
    NotFound,
    Failed(String),
}

fn run_extract_cmd(mut cmd: Command) -> ToolAttempt {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    match cmd.output() {
        Ok(out) if out.status.success() => ToolAttempt::Ok,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let detail = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            if detail.is_empty() {
                ToolAttempt::Failed(format!(
                    "Entpacken fehlgeschlagen (Exit {:?})",
                    out.status.code()
                ))
            } else {
                let short: String = detail.chars().take(90).collect();
                ToolAttempt::Failed(format!("Entpacken fehlgeschlagen: {short}"))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => ToolAttempt::NotFound,
        Err(e) => ToolAttempt::Failed(format!("Archiv-Tool Fehler: {e}")),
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

/// Smart-extracts an archive into `dest_dir`:
/// - Extracts into a hidden staging directory on the same filesystem.
/// - If the archive contains a single top-level directory (ignoring macOS `__MACOSX`),
///   moves that directory directly into `dest_dir` (no `foo/foo/` double-nesting).
/// - Otherwise renames the staging directory to `<archive_stem>` (no tarbomb clutter).
/// - Existing folders are never overwritten (`unique_dir_path`).
pub fn extract_archive(archive: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    if !archive.is_file() {
        return Err("Archivdatei existiert nicht".into());
    }
    let staging_dir = create_extract_staging_dir(dest_dir)?;

    let mut succeeded = false;
    let mut first_failure: Option<String> = None;

    for cmd in build_extract_commands(archive, &staging_dir) {
        match run_extract_cmd(cmd) {
            ToolAttempt::Ok => {
                succeeded = true;
                break;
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

    if !succeeded {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(first_failure
            .unwrap_or_else(|| "Kein passendes Archiv-Tool gefunden (bsdtar / 7zz / tar)".into()));
    }

    let entries: Vec<fs::DirEntry> = fs::read_dir(&staging_dir)
        .map_err(|e| {
            let _ = fs::remove_dir_all(&staging_dir);
            format!("Entpack-Ordner konnte nicht gelesen werden: {e}")
        })?
        .flatten()
        .collect();

    if entries.is_empty() {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err("Archiv ist leer".into());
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
            return match fs::rename(&only_path, &final_dest) {
                Ok(()) => {
                    let _ = fs::remove_dir_all(&staging_dir);
                    Ok(final_dest)
                }
                Err(e) => {
                    let _ = fs::remove_dir_all(&staging_dir);
                    Err(format!("Verschieben fehlgeschlagen: {e}"))
                }
            };
        }
    }

    let stem = archive_folder_stem(archive);
    let final_dest = unique_dir_path(dest_dir, &stem);
    match fs::rename(&staging_dir, &final_dest) {
        Ok(()) => Ok(final_dest),
        Err(e) => {
            let _ = fs::remove_dir_all(&staging_dir);
            Err(format!("Umbenennen fehlgeschlagen: {e}"))
        }
    }
}

/// Compresses a file or directory `src` into `<name>.tar.gz` inside `dest_dir`.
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
        .map_err(|e| format!("tar konnte nicht gestartet werden: {e}"))?;

    if status.success() {
        Ok(out_file)
    } else {
        let _ = fs::remove_file(&out_file);
        Err(format!(
            "Archivieren fehlgeschlagen (Exit {:?})",
            status.code()
        ))
    }
}

/// Fast depth-bounded recursive filename search across subfolders (skips `.git`, `target`, `node_modules`).
pub fn search_recursive(
    root: &Path,
    query: &str,
    show_hidden: bool,
    max_results: usize,
) -> Vec<FileEntry> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut results = Vec::new();
    fn walk(
        dir: &Path,
        root: &Path,
        q: &str,
        show_hidden: bool,
        depth: usize,
        max_results: usize,
        out: &mut Vec<FileEntry>,
    ) {
        if depth > 6 || out.len() >= max_results {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= max_results {
                break;
            }
            let raw_name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && raw_name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok();
            let is_symlink = meta
                .as_ref()
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            let target_meta = if is_symlink {
                fs::metadata(&path).ok()
            } else {
                meta
            };
            let is_dir = target_meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);

            if is_dir && matches!(raw_name.as_str(), ".git" | "target" | "node_modules") {
                continue;
            }

            if raw_name.to_ascii_lowercase().contains(q) {
                let is_exec = target_meta
                    .as_ref()
                    .map(|m| !is_dir && (m.permissions().mode() & 0o111) != 0)
                    .unwrap_or(false);
                let size = if is_dir {
                    0
                } else {
                    target_meta.as_ref().map(|m| m.len()).unwrap_or(0)
                };
                let modified_secs = target_meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let (kind, ext_badge) = classify_entry(&raw_name, is_dir, is_exec);
                let rel_display = path
                    .strip_prefix(root)
                    .ok()
                    .and_then(|p| p.to_str())
                    .map(str::to_string)
                    .unwrap_or(raw_name.clone());
                out.push(FileEntry {
                    name: rel_display,
                    path: path.clone(),
                    is_dir,
                    is_symlink,
                    is_hidden: raw_name.starts_with('.'),
                    size,
                    modified_secs,
                    modified_str: format_timestamp(modified_secs),
                    kind,
                    ext_badge,
                });
            }

            if is_dir && !is_symlink {
                walk(&path, root, q, show_hidden, depth + 1, max_results, out);
            }
        }
    }
    walk(root, root, &q, show_hidden, 0, max_results, &mut results);
    results.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_and_classifies_files() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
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
    fn reads_current_workspace_directory_dirs_first() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let list =
            read_directory(&root, false, "", SortColumn::Name, true).expect("read workspace");
        assert!(!list.is_empty());
        assert!(list[0].is_dir);
        assert!(list.iter().any(|e| e.name == "Cargo.toml"));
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
        let found = search_recursive(&tmp, "needle", false, 20);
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
