use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vexel_protocol::ClipAppConfig;

pub(crate) use vexel_protocol::ipc::{
    MAX_CLIPBOARD_PNG_BYTES as MAX_PNG_BYTES, MAX_CLIPBOARD_TEXT_BYTES as MAX_TEXT_BYTES,
};

fn current_uid_suffix() -> String {
    use std::os::unix::fs::MetadataExt;
    let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
    format!("-{uid}")
}

pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

/// Removes a stored clipboard image together with its cached thumbnail.
fn remove_image_files(path: &Path) {
    let _ = fs::remove_file(crate::thumb::thumb_path(path));
    let _ = fs::remove_file(path);
}

fn write_image(dir: &Path, id: u64, png: &[u8]) -> io::Result<PathBuf> {
    create_private_dir(dir)?;
    let path = dir.join(format!("clip-{id}.png"));
    write_private_file(&path, png)?;
    // Never pair a repaired image or a re-used ID with a stale thumbnail.
    let thumb = crate::thumb::thumb_path(&path);
    let _ = fs::remove_file(&thumb);
    if let Some(t) = crate::thumb::make_from_png(png) {
        let _ = write_private_file(&thumb, &crate::thumb::encode(&t));
    }
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ClipContent {
    Text { text: String },
    Image { path: PathBuf, bytes_len: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipEntry {
    pub id: u64,
    pub hash: u64,
    pub created_unix: u64,
    pub pinned: bool,
    pub content: ClipContent,
}

/// Keep long clipboard lines out of the shaper and notification arguments.
/// The stored text and the searchable text remain complete.
fn preview(text: &str) -> String {
    let Some((end, _)) = text.char_indices().nth(160) else {
        return text.to_owned();
    };
    format!("{}…", &text[..end])
}

impl ClipEntry {
    pub fn preview_lines(&self) -> (String, String) {
        match &self.content {
            ClipContent::Text { text } => {
                let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
                let empty_lbl = vexel_i18n::t("ux.clip_empty_entry");
                let l1 = preview(lines.next().unwrap_or(&empty_lbl));
                let l2 = preview(lines.next().unwrap_or(""));
                let line_count = text.lines().count();
                let chars_lbl = vexel_i18n::t("ux.clip_chars");
                let lines_lbl = vexel_i18n::t("ux.clip_lines");
                let meta = if l2.is_empty() {
                    format!("{} {chars_lbl}", text.chars().count())
                } else if line_count > 2 {
                    format!("{l2}  (+{} {lines_lbl})", line_count - 2)
                } else {
                    l2
                };
                (l1, meta)
            }
            ClipContent::Image { path, bytes_len } => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("image.png");
                let kb = bytes_len.saturating_add(512) / 1024;
                let img_lbl = vexel_i18n::t("ux.clip_image_png");
                (format!("{img_lbl}: {name}"), format!("{kb} KiB"))
            }
        }
    }

    fn matches_query(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        match &self.content {
            ClipContent::Text { text } => text.to_lowercase().contains(query),
            ClipContent::Image { path, .. } => {
                // A short text search shouldn't find every screenshot just because
                // its hidden parent directory contains the typed letter.
                query.len() >= 3
                    && (["bild", "image", "png", "screenshot"]
                        .iter()
                        .any(|kw| kw.starts_with(query))
                        || path.file_name().is_some_and(|name| {
                            name.to_string_lossy().to_lowercase().contains(query)
                        }))
            }
        }
    }

    pub fn age_label(&self) -> String {
        let now = unix_now();
        let diff = now.saturating_sub(self.created_unix);
        if diff < 60 {
            vexel_i18n::tf("ux.clip_age_s", &[("n", &diff.to_string())])
        } else if diff < 3600 {
            vexel_i18n::tf("ux.clip_age_m", &[("n", &(diff / 60).to_string())])
        } else if diff < 86400 {
            vexel_i18n::tf("ux.clip_age_h", &[("n", &(diff / 3600).to_string())])
        } else {
            vexel_i18n::tf("ux.clip_age_d", &[("n", &(diff / 86400).to_string())])
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ClipStore {
    pub next_id: u64,
    pub entries: Vec<ClipEntry>,
}

fn state_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("vexel");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/state/vexel")
}

/// A place the history can live in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Location {
    /// JSON file with the entries.
    file: PathBuf,
    /// Folder of the images the entries point to.
    images: PathBuf,
}

impl Location {
    /// On disk, survives the session.
    fn persistent() -> Self {
        let dir = state_dir();
        Self {
            file: dir.join("clipboard.json"),
            images: dir.join("clip-imgs"),
        }
    }

    /// In the runtime directory, gone after logging out.
    fn volatile() -> Self {
        if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                let dir = PathBuf::from(trimmed);
                return Self {
                    file: dir.join("vexel-clipboard.json"),
                    images: dir.join("vexel-clip-imgs"),
                };
            }
        }
        let uid = current_uid_suffix();
        let dir = PathBuf::from("/tmp");
        Self {
            file: dir.join(format!("vexel-clipboard{uid}.json")),
            images: dir.join(format!("vexel-clip-imgs{uid}")),
        }
    }

    /// Where the settings want the history, and the place it may still be in.
    fn current_and_other() -> (Self, Self) {
        Self::for_config(&clip_cfg())
    }

    fn for_config(config: &ClipAppConfig) -> (Self, Self) {
        if config.persist_history {
            (Self::persistent(), Self::volatile())
        } else {
            (Self::volatile(), Self::persistent())
        }
    }

    /// Deletes what a history that moved away left here. Images in `entries` stay.
    fn clear_leftovers(&self, entries: &[ClipEntry]) -> io::Result<()> {
        // Keep the old images intact until the old history has actually gone.
        // Only failures before this point can safely roll a migration back.
        match fs::remove_file(&self.file) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if !owned_directory(&self.images) {
            return Ok(());
        }
        let Ok(files) = fs::read_dir(&self.images) else {
            return Ok(());
        };
        let in_use: std::collections::HashSet<_> = entries
            .iter()
            .filter_map(|entry| match &entry.content {
                ClipContent::Image { path, .. } if path.parent() == Some(&self.images) => {
                    Some(entry.id)
                }
                _ => None,
            })
            .collect();
        for file in files.flatten() {
            if file
                .file_name()
                .to_str()
                .and_then(image_file_id)
                .is_some_and(|id| !in_use.contains(&id))
            {
                let _ = fs::remove_file(file.path());
            }
        }
        // Only goes when it is empty.
        let _ = fs::remove_dir(&self.images);
        Ok(())
    }
}

/// Match only filenames generated by the store. A backup or an unrelated
/// file with the same prefix must survive a change of history location.
fn image_file_id(name: &str) -> Option<u64> {
    let (digits, extension) = name.strip_prefix("clip-")?.split_once('.')?;
    let id = digits.parse::<u64>().ok()?;
    (matches!(extension, "png" | "thumb") && id.to_string() == digits).then_some(id)
}

pub(crate) fn read_image_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    if !path.parent().is_some_and(owned_directory) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    vexel_protocol::sys::files::read_bounded_file(path, limit)
}

fn owned_directory(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && m.uid() == unsafe { libc::geteuid() })
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if !owned_directory(dir) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// `clip.kdl`, re-parsed only when it changes. A single `--ingest-*` run used to parse
/// the KDL file three times; the long-running picker still sees settings changes.
fn clip_cfg() -> ClipAppConfig {
    vexel_protocol::app_config_path("clip")
        .map(|path| clip_cfg_at(&path))
        .unwrap_or_default()
}

fn clip_cfg_at(path: &Path) -> ClipAppConfig {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Mutex;
    // Atomic replacements can have the same timestamp, especially on a coarse
    // filesystem. Missing this change could put session-only history back on disk.
    type Revision = (u64, u64, i64, i64);
    static CACHE: Mutex<Option<(Revision, ClipAppConfig)>> = Mutex::new(None);
    let Ok(meta) = fs::metadata(path) else {
        return ClipAppConfig::default();
    };
    let revision = (meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec());
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached, cfg)) = guard.as_ref() {
        if *cached == revision {
            return cfg.clone();
        }
    }
    let cfg = ClipAppConfig::from_file(path).unwrap_or_default();
    *guard = Some((revision, cfg.clone()));
    cfg
}

/// Exclusive advisory lock serializing read-modify-write cycles on the history file.
/// The WM may run several `vexel-clip --ingest-*` processes concurrently; without the lock
/// they could each load the same old history and the last writer would drop the others'
/// entries. Released when the returned file is dropped.
fn lock_store() -> io::Result<fs::File> {
    let path = Location::volatile().file.with_extension("lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

impl ClipStore {
    pub fn matching_indices(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| entry.matches_query(&query).then_some(i))
            .collect()
    }

    pub fn load() -> io::Result<Self> {
        let (here, other) = Location::current_and_other();
        Self::load_from(&here, &other)
    }

    /// Missing history is normal. An unreadable or damaged history must never turn
    /// into an empty one that the next copy could silently overwrite.
    fn load_from(here: &Location, other: &Location) -> io::Result<Self> {
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        for location in [here, other] {
            let mut file = match fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(&location.file)
            {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let mut raw = String::new();
            file.read_to_string(&mut raw)?;
            let mut store: Self = serde_json::from_str(&raw).map_err(io::Error::other)?;
            let mut ids = std::collections::HashSet::new();
            for entry in &store.entries {
                if !ids.insert(entry.id) || entry.id >= store.next_id {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if let ClipContent::Image { path, .. } = &entry.content {
                    let name = format!("clip-{}.png", entry.id);
                    if ![here, other]
                        .iter()
                        .any(|place| place.images.join(&name) == *path)
                    {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
            }
            if store.next_id == u64::MAX {
                return Err(io::ErrorKind::InvalidData.into());
            }
            store.sort_entries();
            return Ok(store);
        }
        Ok(Self {
            next_id: 1,
            entries: Vec::new(),
        })
    }

    pub fn update(op: impl FnOnce(&mut Self) -> bool) -> io::Result<Self> {
        let _lock = lock_store()?;
        let (here, other) = Location::current_and_other();
        if here == Location::persistent() {
            create_private_dir(&state_dir())?;
        }
        Self::update_at(&here, &other, op)
    }

    fn image_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.content {
                ClipContent::Image { path, .. } => Some(path),
                ClipContent::Text { .. } => None,
            })
    }

    fn update_at(
        here: &Location,
        other: &Location,
        op: impl FnOnce(&mut Self) -> bool,
    ) -> io::Result<Self> {
        let store = Self::load_from(here, other)?;
        store.edit(here, other, false, op)
    }

    /// Take the lock before changing the setting. Otherwise an ingest process
    /// could load the old store, then unknowingly save on top of the new one.
    pub fn configure(next: &ClipAppConfig) -> io::Result<Self> {
        let _lock = lock_store()?;
        let previous = ClipAppConfig::load();
        let (here, other) = Location::for_config(&previous);
        if next.persist_history {
            create_private_dir(&state_dir())?;
        }
        Self::configure_at(&here, &other, &previous, next, |config| {
            config.save().map_err(io::Error::other)
        })
    }

    fn configure_at(
        here: &Location,
        other: &Location,
        previous: &ClipAppConfig,
        next: &ClipAppConfig,
        save: impl Fn(&ClipAppConfig) -> io::Result<()>,
    ) -> io::Result<Self> {
        let store = Self::load_from(here, other)?;
        let moving = previous.persist_history != next.persist_history;
        let (target, old) = if moving { (other, here) } else { (here, other) };
        // Check before publishing or deleting anything. Once the first old PNG
        // has been removed a failed migration can no longer be rolled back.
        if moving
            && store
                .image_paths()
                .any(|path| path.parent() == Some(&old.images))
        {
            let dir = std::ffi::CString::new(old.images.as_os_str().as_encoded_bytes())?;
            // SAFETY: dir is a NUL-terminated path, valid for the duration of access(2).
            if unsafe { libc::access(dir.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        save(next)?;
        let result = store.edit(target, old, moving, |s| {
            s.apply_history_limit(next.max_history);
            true
        });
        if result.is_err() {
            save(previous)?;
        }
        result
    }

    fn edit(
        mut self,
        here: &Location,
        other: &Location,
        moving: bool,
        op: impl FnOnce(&mut Self) -> bool,
    ) -> io::Result<Self> {
        let mut removed: std::collections::HashSet<_> = self.image_paths().cloned().collect();
        if op(&mut self) {
            if let Err(e) = self.save_to(here, other, moving) {
                // Don't leave a new, unreferenced copy of a private image behind.
                for path in self.image_paths().filter(|path| !removed.contains(*path)) {
                    if path.parent().is_some_and(owned_directory) {
                        remove_image_files(path);
                    }
                }
                return Err(e);
            }
            // Only retire images after the new JSON is visible.
            for path in self.image_paths() {
                removed.remove(path);
            }
            for path in removed {
                if path.parent().is_some_and(owned_directory) {
                    remove_image_files(&path);
                }
            }
        }
        Ok(self)
    }

    fn save_to(&mut self, here: &Location, other: &Location, moving: bool) -> io::Result<()> {
        self.bring_images_to(&here.images);
        if moving
            && self
                .image_paths()
                .any(|path| path.parent() != Some(&here.images))
        {
            return Err(io::Error::other("could not move all clipboard images"));
        }
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        write_private_file(&here.file, &json)?;
        if let Err(e) = other.clear_leftovers(&self.entries) {
            if moving {
                // A stale persistent JSON would resurrect private entries after
                // logout. Undo this publication before edit retires staged images.
                fs::remove_file(&here.file)?;
                return Err(e);
            }
        }
        Ok(())
    }

    /// Copies images that lie elsewhere into `dir`. An image that cannot be copied keeps its
    /// old place.
    fn bring_images_to(&mut self, dir: &Path) {
        for entry in &mut self.entries {
            let ClipContent::Image { path, .. } = &mut entry.content else {
                continue;
            };
            if path.parent() == Some(dir) {
                continue;
            }
            let Ok(png) = read_image_file(path, MAX_PNG_BYTES) else {
                continue;
            };
            if create_private_dir(dir).is_err() {
                continue;
            }
            let target = dir.join(format!("clip-{}.png", entry.id));
            if write_private_file(&target, &png).is_err() {
                continue;
            }
            let thumb = crate::thumb::thumb_path(&target);
            let copied = crate::thumb::read_cached(&crate::thumb::thumb_path(path))
                .and_then(|bytes| write_private_file(&thumb, &bytes));
            if copied.is_err() {
                // Made again from the image when it is needed.
                let _ = fs::remove_file(&thumb);
            }
            *path = target;
        }
    }

    pub fn apply_history_limit(&mut self, max_history: usize) {
        let limit = max_history.clamp(10, 500);
        self.sort_entries();
        let mut kept = 0;
        self.entries.retain(|entry| {
            kept += 1;
            entry.pinned || kept <= limit
        });
    }

    pub fn sort_entries(&mut self) {
        self.entries.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.created_unix.cmp(&a.created_unix))
        });
    }

    // Keep the new copy first even if the system clock moved backwards. Otherwise
    // trimming a full history can immediately discard a newly written image.
    fn copy_time(&self) -> u64 {
        self.entries
            .iter()
            .fold(unix_now(), |now, entry| now.max(entry.created_unix))
    }

    // Stable sort preserves copy order within the same second. Keep the entry id
    // stable so a popup which is already open can still address the same item.
    fn touch_entry(&mut self, index: usize, pin: bool) {
        let copied = self.copy_time();
        let mut entry = self.entries.remove(index);
        entry.pinned |= pin;
        entry.created_unix = copied;
        self.entries.insert(0, entry);
        self.sort_entries();
    }

    pub fn push_text(&mut self, text: String) -> bool {
        self.insert_text(text, false)
    }

    pub fn restore_text(&mut self, entry: &ClipEntry) {
        if let ClipContent::Text { text } = &entry.content {
            self.insert_text(text.clone(), entry.pinned);
        }
    }

    fn insert_text(&mut self, text: String, pinned: bool) -> bool {
        if text.trim().is_empty() || text.len() > MAX_TEXT_BYTES {
            return false;
        }
        let h = hash_bytes(text.as_bytes());
        if let Some(index) = self.entries.iter().position(|e| {
            e.hash == h
                && matches!(&e.content, ClipContent::Text { text: existing_text } if existing_text == &text)
        }) {
            self.touch_entry(index, pinned);
            return true;
        }
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        self.entries.insert(
            0,
            ClipEntry {
                id,
                hash: h,
                created_unix: self.copy_time(),
                pinned,
                content: ClipContent::Text { text },
            },
        );
        self.apply_history_limit(clip_cfg().max_history);
        true
    }

    pub fn push_png(&mut self, png_bytes: &[u8]) -> bool {
        let config = clip_cfg();
        let dir = Location::for_config(&config).0.images;
        self.push_png_at(png_bytes, &dir, config.max_history)
    }

    fn push_png_at(&mut self, png_bytes: &[u8], dir: &Path, max_history: usize) -> bool {
        if png_bytes.len() < 16
            || png_bytes.len() > MAX_PNG_BYTES
            || !png_bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return false;
        }
        let h = hash_bytes(png_bytes);
        if let Some(index) = self.entries.iter().position(|e| {
            e.hash == h
                && matches!(&e.content, ClipContent::Image { bytes_len, .. } if *bytes_len == png_bytes.len())
        }) {
            // A missing file also blocks a later change of history location.
            // Repair it in place without losing the user's pin or entry ID.
            let entry = &mut self.entries[index];
            if let ClipContent::Image { path, bytes_len } = &mut entry.content {
                let intact = path.parent() == Some(dir)
                    && owned_directory(dir)
                    && path.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == *bytes_len as u64);
                if !intact {
                    let Ok(repaired) = write_image(dir, entry.id, png_bytes) else {
                        return false;
                    };
                    *path = repaired;
                }
            }
            self.touch_entry(index, false);
            return true;
        }
        // A history filled entirely with pins would discard the entry immediately.
        // Do not write an image or a thumbnail in that case.
        if self.entries.iter().filter(|e| e.pinned).count() >= max_history.clamp(10, 500) {
            return false;
        }
        let id = self.next_id.max(1);
        let Ok(path) = write_image(dir, id, png_bytes) else {
            return false;
        };
        self.next_id = id + 1;
        self.entries.insert(
            0,
            ClipEntry {
                id,
                hash: h,
                created_unix: self.copy_time(),
                pinned: false,
                content: ClipContent::Image {
                    path,
                    bytes_len: png_bytes.len(),
                },
            },
        );
        self.apply_history_limit(max_history);
        true
    }

    pub fn toggle_pin(&mut self, id: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.pinned = !e.pinned;
        }
        self.sort_entries();
    }

    pub fn delete(&mut self, id: u64) {
        self.entries.retain(|entry| entry.id != id);
    }

    pub fn clear_unpinned(&mut self, confirmed: &std::collections::HashSet<u64>) {
        self.entries
            .retain(|entry| entry.pinned || !confirmed.contains(&entry.id));
    }
}

pub fn restore_to_clipboard(entry: &ClipEntry) -> bool {
    match &entry.content {
        ClipContent::Text { text } => vexel_ui::write_clipboard_text(text),
        ClipContent::Image { path, .. } => {
            path.parent().is_some_and(owned_directory)
                && (vexel_ui::widgets::set_wm_clipboard(None, Some(path))
                    || read_image_file(path, MAX_PNG_BYTES).is_ok_and(|bytes| {
                        bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                            && vexel_protocol::sys::wl_copy(&bytes, Some("image/png"))
                    }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TwoPlaces {
        dir: PathBuf,
        disk: Location,
        session: Location,
    }

    impl TwoPlaces {
        fn new(label: &str) -> Self {
            let dir = env::temp_dir().join(format!("vexel-clip-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let place = |name: &str| {
                let dir = dir.join(name);
                fs::create_dir_all(&dir).unwrap();
                Location {
                    file: dir.join("clipboard.json"),
                    images: dir.join("imgs"),
                }
            };
            Self {
                disk: place("disk"),
                session: place("session"),
                dir,
            }
        }
    }

    impl Drop for TwoPlaces {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn image_entry(place: &Location, id: u64, png: &[u8]) -> ClipEntry {
        fs::create_dir_all(&place.images).unwrap();
        let path = place.images.join(format!("clip-{id}.png"));
        fs::write(&path, png).unwrap();
        fs::write(crate::thumb::thumb_path(&path), b"thumb").unwrap();
        ClipEntry {
            id,
            hash: id,
            created_unix: id,
            pinned: true,
            content: ClipContent::Image {
                path,
                bytes_len: png.len(),
            },
        }
    }

    fn image_path(entry: &ClipEntry) -> &Path {
        match &entry.content {
            ClipContent::Image { path, .. } => path,
            ClipContent::Text { .. } => panic!("not an image"),
        }
    }

    #[test]
    fn replacing_settings_with_the_same_mtime_still_disables_disk_history() {
        let places = TwoPlaces::new("config-mtime");
        let path = places.dir.join("clip.kdl");
        let publish = |persist_history| {
            let cfg = ClipAppConfig {
                persist_history,
                ..Default::default()
            };
            write_private_file(&path, cfg.to_kdl_string().as_bytes()).unwrap();
            fs::File::open(&path)
                .unwrap()
                .set_modified(UNIX_EPOCH)
                .unwrap();
        };
        publish(true);
        assert!(clip_cfg_at(&path).persist_history);
        publish(false);
        assert!(!clip_cfg_at(&path).persist_history);
    }

    #[test]
    fn private_files_replace_links_without_touching_their_targets() {
        let places = TwoPlaces::new("links");
        let target = &places.disk.file;
        let link = &places.session.file;
        fs::write(target, b"existing").unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
        write_private_file(link, b"new").unwrap();
        assert_eq!(fs::read(target).unwrap(), b"existing");
        assert_eq!(fs::read(link).unwrap(), b"new");
        assert_eq!(link.metadata().unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn a_linked_image_folder_is_never_used_for_writes_or_cleanup() {
        let places = TwoPlaces::new("dir-link");
        let entry = image_entry(&places.disk, 1, b"picture");
        std::os::unix::fs::symlink(&places.disk.images, &places.session.images).unwrap();
        assert!(create_private_dir(&places.session.images).is_err());
        places.session.clear_leftovers(&[]).unwrap();
        assert_eq!(fs::read(image_path(&entry)).unwrap(), b"picture");
    }

    #[test]
    fn image_reads_reject_links_special_files_and_oversized_data() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("clip-1.png");
        fs::write(&image, b"data").unwrap();
        assert_eq!(read_image_file(&image, 4).unwrap(), b"data");
        assert_eq!(
            read_image_file(&image, 3).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&image, &link).unwrap();
        assert!(read_image_file(&link, 4).is_err());
        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_image_file(&fifo, 4).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(crate::thumb::load(&fifo, 16).map(|t| t.1), None);
        let mut store = ClipStore::default();
        assert!(!store.push_png(&[0; 16]));
        assert!(store.entries.is_empty());
    }

    #[test]
    fn cleanup_preserves_unrelated_files_and_both_parts_of_live_images() {
        let places = TwoPlaces::new("leftovers");
        let place = &places.disk;
        let live = image_entry(place, 1, b"live");
        let stale = image_entry(place, 2, b"stale");
        let extra = [
            "clip-note.png",
            "clip-2.png.bak",
            "clip-02.thumb",
            "clip-+2.png",
            "notes",
        ];
        for name in extra {
            fs::write(place.images.join(name), b"keep").unwrap();
        }
        place.clear_leftovers(std::slice::from_ref(&live)).unwrap();
        for name in extra {
            assert_eq!(fs::read(place.images.join(name)).unwrap(), b"keep");
        }
        assert!(image_path(&live).exists());
        assert!(crate::thumb::thumb_path(image_path(&live)).exists());
        assert!(!image_path(&stale).exists());
        assert!(!crate::thumb::thumb_path(image_path(&stale)).exists());
    }

    #[test]
    fn the_history_moves_with_its_images_when_the_setting_changes() {
        let places = TwoPlaces::new("move");
        for (from, to) in [
            (&places.session, &places.disk),
            (&places.disk, &places.session),
        ] {
            let mut store = ClipStore {
                next_id: 8,
                entries: vec![image_entry(from, 7, b"picture")],
            };
            store.save_to(from, to, false).unwrap();
            // Left behind by an earlier version that did not move images.
            fs::write(from.images.join("clip-3.png"), b"old").unwrap();

            // The setting was changed: the history is found and brought over.
            let mut store = ClipStore::load_from(to, from).unwrap();
            assert_eq!(store.entries.len(), 1);
            store.save_to(to, from, false).unwrap();

            let store = ClipStore::load_from(to, from).unwrap();
            assert_eq!(store.next_id, 8);
            let path = image_path(&store.entries[0]);
            assert_eq!(path, to.images.join("clip-7.png"));
            assert_eq!(fs::read(path).unwrap(), b"picture");
            assert_eq!(fs::read(crate::thumb::thumb_path(path)).unwrap(), b"thumb");
            assert!(!from.file.exists());
            assert!(!from.images.exists());
            let _ = fs::remove_dir_all(&to.images);
            let _ = fs::remove_file(&to.file);
        }
    }

    #[test]
    fn nothing_is_deleted_when_the_history_cannot_be_moved() {
        let places = TwoPlaces::new("fail");
        let (here, other) = (&places.disk, &places.session);
        let mut store = ClipStore {
            next_id: 8,
            entries: vec![image_entry(other, 7, b"picture")],
        };
        store.save_to(other, here, false).unwrap();

        // The images can't be copied: they stay in use where they are.
        fs::write(&here.images, b"in the way").unwrap();
        let mut store = ClipStore::load_from(here, other).unwrap();
        store.save_to(here, other, false).unwrap();
        let path = image_path(&store.entries[0]).to_path_buf();
        assert_eq!(path, other.images.join("clip-7.png"));
        assert_eq!(fs::read(&path).unwrap(), b"picture");
        assert_eq!(ClipStore::load_from(here, other).unwrap().entries.len(), 1);

        // The list itself can't be written: the old one stays.
        store.save_to(other, here, false).unwrap();
        fs::create_dir(&here.file).unwrap();
        assert!(store.save_to(here, other, false).is_err());
        assert!(other.file.exists());
        assert!(path.exists());
    }

    #[test]
    fn a_failed_settings_change_rolls_back_the_location_and_removes_unpublished_images() {
        let places = TwoPlaces::new("config");
        let (from, to) = (&places.disk, &places.session);
        let mut store = ClipStore {
            next_id: 8,
            entries: vec![image_entry(from, 7, b"private")],
        };
        store.save_to(from, to, false).unwrap();
        let previous = ClipAppConfig::default();
        let next = ClipAppConfig {
            persist_history: false,
            ..previous
        };
        let saved = std::cell::RefCell::new(Vec::new());
        fs::create_dir(&to.file).unwrap();
        let result = ClipStore::configure_at(from, to, &previous, &next, |cfg| {
            saved.borrow_mut().push(cfg.persist_history);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(*saved.borrow(), [false, true]);
        assert_eq!(
            fs::read(from.images.join("clip-7.png")).unwrap(),
            b"private"
        );
        assert!(!to.images.join("clip-7.png").exists());
        assert!(from.file.exists());

        fs::remove_dir(&to.file).unwrap();
        fs::remove_dir(&to.images).unwrap();
        fs::write(&to.images, "not a directory").unwrap();
        assert!(ClipStore::configure_at(from, to, &previous, &next, |_| Ok(())).is_err());
        assert!(!to.file.exists());
        assert!(from.file.exists());
    }

    #[test]
    fn disabling_persistence_cannot_leave_pictures_in_a_read_only_directory() {
        if unsafe { libc::geteuid() } == 0 {
            return; // root can still remove files here
        }
        let places = TwoPlaces::new("readonly-images");
        let (from, to) = (&places.disk, &places.session);
        let mut store = ClipStore {
            next_id: 8,
            entries: vec![image_entry(from, 7, b"private")],
        };
        store.save_to(from, to, false).unwrap();
        let next = ClipAppConfig {
            persist_history: false,
            ..Default::default()
        };
        fs::set_permissions(&from.images, fs::Permissions::from_mode(0o500)).unwrap();
        let result =
            ClipStore::configure_at(from, to, &ClipAppConfig::default(), &next, |_| Ok(()));
        fs::set_permissions(&from.images, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert!(from.file.exists());
        assert!(from.images.join("clip-7.png").exists());
        assert!(!to.file.exists());
    }

    #[test]
    fn disabling_persistence_fails_if_the_old_history_cannot_be_removed() {
        let places = TwoPlaces::new("remove-old");
        let (from, to) = (&places.disk, &places.session);
        let mut store = ClipStore {
            next_id: 8,
            entries: vec![image_entry(from, 7, b"private")],
        };
        store.push_text("session notes".into());
        store.save_to(from, to, false).unwrap();
        let original = fs::read(&from.file).unwrap();
        let next = ClipAppConfig {
            persist_history: false,
            ..Default::default()
        };
        let saved = std::cell::RefCell::new(Vec::new());
        // Make unlink fail even on builders running as root. The original JSON
        // stays available to restore while the source path is occupied.
        let backup = from.file.with_extension("backup");
        let result = ClipStore::configure_at(from, to, &ClipAppConfig::default(), &next, |cfg| {
            saved.borrow_mut().push(cfg.persist_history);
            if cfg.persist_history {
                fs::remove_dir(&from.file)?;
                fs::rename(&backup, &from.file)?;
            } else {
                fs::rename(&from.file, &backup)?;
                fs::create_dir(&from.file)?;
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(*saved.borrow(), [false, true]);
        assert_eq!(fs::read(&from.file).unwrap(), original);
        assert_eq!(
            fs::read(from.images.join("clip-7.png")).unwrap(),
            b"private"
        );
        assert!(!to.file.exists());
        assert!(!to.images.join("clip-7.png").exists());
    }

    #[test]
    fn copying_a_missing_image_again_repairs_the_pin_and_allows_migration() {
        let places = TwoPlaces::new("repair");
        let (here, other) = (&places.disk, &places.session);
        let png = b"\x89PNG\r\n\x1a\nnew image";
        let mut store = ClipStore::default();
        assert!(store.push_png_at(png, &here.images, 10));
        store.toggle_pin(1);
        store.save_to(here, other, false).unwrap();
        let path = image_path(&store.entries[0]);
        fs::remove_file(path).unwrap();
        fs::write(crate::thumb::thumb_path(path), b"stale").unwrap();

        let saved =
            ClipStore::update_at(here, other, |s| s.push_png_at(png, &here.images, 10)).unwrap();
        assert_eq!(saved.entries.len(), 1);
        assert!(saved.entries[0].pinned);
        assert_eq!(saved.entries[0].id, 1);
        assert_eq!(fs::read(path).unwrap(), png);
        assert!(!crate::thumb::thumb_path(path).exists());
        let next = ClipAppConfig {
            persist_history: false,
            ..Default::default()
        };
        let moved =
            ClipStore::configure_at(here, other, &ClipAppConfig::default(), &next, |_| Ok(()))
                .unwrap();
        assert_eq!(fs::read(image_path(&moved.entries[0])).unwrap(), png);
        assert!(!path.exists());
    }

    #[test]
    fn a_clock_rollback_cannot_leave_the_newest_image_outside_the_history() {
        let places = TwoPlaces::new("clock");
        let (here, other) = (&places.disk, &places.session);
        let future = unix_now() + 3600;
        let mut store = ClipStore {
            next_id: 11,
            entries: (1..=10)
                .map(|id| ClipEntry {
                    pinned: false,
                    created_unix: future - id,
                    ..image_entry(here, id, b"old")
                })
                .collect(),
        };
        store.save_to(here, other, false).unwrap();
        let png = b"\x89PNG\r\n\x1a\nnew image";
        ClipStore::update_at(here, other, |s| s.push_png_at(png, &here.images, 10)).unwrap();
        let store = ClipStore::load_from(here, other).unwrap();
        let path = here.images.join("clip-11.png");
        assert_eq!(fs::read(&path).unwrap(), png);
        assert_eq!(store.entries.len(), 10);
        assert_eq!(image_path(&store.entries[0]), path);
        assert!(!here.images.join("clip-10.png").exists());
        assert!(!here.images.join("clip-10.thumb").exists());
    }

    #[test]
    fn a_damaged_history_is_never_replaced_by_a_new_copy() {
        let places = TwoPlaces::new("bad");
        let (here, other) = (&places.disk, &places.session);
        fs::write(&here.file, b"broken json").unwrap();
        assert!(ClipStore::update_at(here, other, |s| s.push_text("new".into())).is_err());
        assert_eq!(fs::read(&here.file).unwrap(), b"broken json");
    }

    #[test]
    fn failed_edits_leave_old_images_intact_until_the_json_is_published() {
        let places = TwoPlaces::new("rollback");
        let (here, other) = (&places.disk, &places.session);
        let mut store = ClipStore {
            next_id: 8,
            entries: vec![image_entry(here, 7, b"keep")],
        };
        store.save_to(here, other, false).unwrap();
        let image = image_path(&store.entries[0]);
        let original = here.file.with_extension("previous");
        let result = ClipStore::update_at(here, other, |s| {
            fs::rename(&here.file, &original).unwrap();
            fs::create_dir(&here.file).unwrap();
            s.delete(7);
            true
        });
        assert!(result.is_err());
        assert_eq!(fs::read(image).unwrap(), b"keep");
        assert!(crate::thumb::thumb_path(image).exists());
        fs::remove_dir(&here.file).unwrap();
        fs::rename(original, &here.file).unwrap();
        ClipStore::update_at(here, other, |s| {
            s.delete(7);
            true
        })
        .unwrap();
        assert!(!image.exists());
        assert!(!crate::thumb::thumb_path(image).exists());
    }

    #[test]
    fn search_ignores_case_beyond_ascii() {
        let mut store = ClipStore {
            next_id: 1,
            entries: Vec::new(),
        };
        assert!(store.push_text("Äpfel und Öl kaufen".into()));
        for query in ["äpfel", "ÖL", "  Kaufen "] {
            assert_eq!(store.matching_indices(query), [0]);
        }
        assert!(store.matching_indices("birnen").is_empty());
    }

    #[test]
    fn large_text_is_searchable_beyond_the_short_preview() {
        let mut store = ClipStore::default();
        let text = format!("{}€\n{}Treffer", "ä".repeat(120_000), "x".repeat(120_000));
        assert!(store.push_text(text));
        let (first, second) = store.entries[0].preview_lines();
        assert_eq!(first, format!("{}…", "ä".repeat(160)));
        assert_eq!(second, format!("{}…", "x".repeat(160)));
        assert_eq!(store.matching_indices("treffer"), [0]);
    }

    #[test]
    fn image_search_ignores_hidden_path_components() {
        let places = TwoPlaces::new("hidden");
        let entry = image_entry(&places.disk, 1, b"example");
        for query in ["e", "p", "vexel", "hidden"] {
            assert!(!entry.matches_query(query));
        }
        for query in ["bil", "scr", "png", "clip-1"] {
            assert!(entry.matches_query(query));
        }
    }

    #[test]
    fn deduplicates_pins_and_clears_only_the_confirmed_entries() {
        let mut store = ClipStore::default();
        assert!(store.push_text("first".into()));
        let first = store.entries[0].id;
        assert!(store.push_text("second".into()));
        // The second item was inserted more recently, but both have the same timestamp.
        store.entries[0].created_unix = unix_now();
        assert!(store.push_text("first".into()));
        assert_eq!(store.entries.len(), 2);
        assert_eq!(store.entries[0].id, first);
        let confirmed = store.entries.iter().map(|e| e.id).collect();
        store.toggle_pin(first);
        // A separate ingest arrived after the popup asked for confirmation.
        store.push_text("new third entry".into());
        store.clear_unpinned(&confirmed);
        assert_eq!(store.entries.len(), 2);
        assert!(store.entries[0].pinned);
        assert_eq!(store.entries[0].id, first);
        assert_eq!(store.matching_indices("new third"), [1]);
    }

    #[test]
    fn undo_restores_the_pin_even_if_the_text_has_been_copied_again() {
        let mut store = ClipStore::default();
        store.push_text("keep".into());
        store.toggle_pin(store.entries[0].id);
        let deleted = store.entries[0].clone();
        store.delete(deleted.id);
        store.push_text("keep".into());
        store.restore_text(&deleted);
        assert_eq!(store.entries.len(), 1);
        assert!(store.entries[0].pinned);
        assert_eq!(store.entries[0].content, deleted.content);
    }
}
