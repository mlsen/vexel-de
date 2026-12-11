use std::env;
use std::ffi::CString;
use std::fs;
use std::io;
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

    pub fn label(self) -> &'static str {
        match self {
            EntryKind::Dir => "Ordner",
            EntryKind::Code => "Code",
            EntryKind::Config => "Config",
            EntryKind::Text => "Dokument",
            EntryKind::Image => "Bild",
            EntryKind::AudioVideo => "Medien",
            EntryKind::Archive => "Archiv",
            EntryKind::Binary => "Programm",
            EntryKind::File => "Datei",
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
        label: "Home".into(),
        badge: "HM".into(),
        path: home.clone(),
    }];

    let candidates: &[(&str, &str, &[&str])] = &[
        ("Desktop", "DK", &["Desktop", "Schreibtisch"]),
        ("Dokumente", "DO", &["Documents", "Dokumente"]),
        ("Downloads", "DL", &["Downloads"]),
        ("Bilder", "IM", &["Pictures", "Bilder"]),
        ("Code", "CD", &["Code", "Projects", "src"]),
    ];
    for &(label, badge, names) in candidates {
        for name in names {
            let p = home.join(name);
            if p.is_dir() {
                places.push(SidebarPlace {
                    label: label.into(),
                    badge: badge.into(),
                    path: p,
                });
                break;
            }
        }
    }

    places.push(SidebarPlace {
        label: "Dateisystem /".into(),
        badge: "/".into(),
        path: PathBuf::from("/"),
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
            if target.starts_with("/media/") || target.starts_with("/run/media/") || target.starts_with("/mnt/") {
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
        "zip" | "tar" | "gz" | "xz" | "zst" | "bz2" | "7z" | "rar" | "deb" | "rpm" => {
            EntryKind::Archive
        }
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

pub fn read_directory(
    dir: &Path,
    show_hidden: bool,
    filter: &str,
    sort_col: SortColumn,
    sort_asc: bool,
) -> Result<Vec<FileEntry>, String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("Kann {} nicht lesen: {e}", dir.display()))?;
    let filter_lower = filter.trim().to_ascii_lowercase();
    let mut entries = Vec::new();

    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        if is_hidden && !show_hidden {
            continue;
        }
        if !filter_lower.is_empty() && !name.to_ascii_lowercase().contains(&filter_lower) {
            continue;
        }
        let path = item.path();
        let sym_meta = fs::symlink_metadata(&path).ok();
        let is_symlink = sym_meta
            .as_ref()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let meta = fs::metadata(&path).ok().or(sym_meta);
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

    entries.sort_by(|a, b| {
        // Directories always grouped before files (Windows Explorer / Power-User convention)
        match (a.is_dir, b.is_dir) {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        let ord = match sort_col {
            SortColumn::Name => a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()),
            SortColumn::Size => a
                .size
                .cmp(&b.size)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
            SortColumn::Kind => a
                .ext_badge
                .cmp(&b.ext_badge)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
            SortColumn::Modified => a
                .modified_secs
                .cmp(&b.modified_secs)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
        };
        if sort_asc { ord } else { ord.reverse() }
    });

    Ok(entries)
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
    format!(
        "{:02}.{:02}.{:04} {:02}:{:02}",
        tm.tm_mday,
        tm.tm_mon + 1,
        tm.tm_year + 1900,
        tm.tm_hour,
        tm.tm_min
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
    if !candidate.exists() {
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

    for i in 1..1000 {
        let next = dest_dir.join(format!("{stem} ({i}){ext}"));
        if !next.exists() {
            return next;
        }
    }
    dest_dir.join(format!("{stem}_copy{ext}"))
}

pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

pub fn move_entry(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    // Cross-filesystem fallback: copy + delete
    copy_recursive(src, dst)?;
    if src.is_dir() {
        fs::remove_dir_all(src)?;
    } else {
        fs::remove_file(src)?;
    }
    Ok(())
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
        .ok_or_else(|| "Ungültiger Dateiname".to_string())?;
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
        path.display()
    );
    let _ = fs::write(info_dir.join(format!("{trash_name}.trashinfo")), info_content);

    move_entry(path, &dst).map_err(|e| format!("Konnte nicht in Papierkorb verschieben: {e}"))?;
    Ok(dst)
}

/// Permanently deletes a file or directory (useful on SMB/NFS shares to avoid copying to local Trash).
pub fn permanent_delete(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Löschen fehlgeschlagen: {e}"))?;
    if meta.is_dir() {
        fs::remove_dir_all(path).map_err(|e| format!("Ordner löschen fehlgeschlagen: {e}"))
    } else {
        fs::remove_file(path).map_err(|e| format!("Datei löschen fehlgeschlagen: {e}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_and_classifies_files() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2.0 KiB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(classify_entry("main.rs", false, false), (EntryKind::Code, "RS".into()));
        assert_eq!(classify_entry("vexel.kdl", false, false), (EntryKind::Config, "KDL".into()));
        assert_eq!(classify_entry("src", true, false), (EntryKind::Dir, "DIR".into()));
    }

    #[test]
    fn reads_current_workspace_directory_dirs_first() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let list = read_directory(&root, false, "", SortColumn::Name, true).expect("read workspace");
        assert!(!list.is_empty());
        assert!(list[0].is_dir);
        assert!(list.iter().any(|e| e.name == "Cargo.toml"));
    }
}
