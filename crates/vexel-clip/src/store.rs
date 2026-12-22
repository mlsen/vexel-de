use std::collections::hash_map::DefaultHasher;
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vexel_protocol::ClipAppConfig;

pub(crate) const MAX_TEXT_BYTES: usize = 512 * 1024;
pub(crate) const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;

fn current_uid_suffix() -> String {
    use std::os::unix::fs::MetadataExt;
    let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0);
    format!("-{uid}")
}

pub(crate) fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.flush()?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Removes a stored clipboard image together with its cached thumbnail.
fn remove_image_files(path: &std::path::Path) {
    let _ = fs::remove_file(crate::thumb::thumb_path(path));
    let _ = fs::remove_file(path);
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

impl ClipEntry {
    pub fn preview_lines(&self) -> (String, String) {
        match &self.content {
            ClipContent::Text { text } => {
                let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
                let empty_lbl = vexel_i18n::t("ux.clip_empty_entry");
                let l1 = lines.next().unwrap_or(&empty_lbl).to_string();
                let l2 = lines.next().unwrap_or("").to_string();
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
                let kb = (*bytes_len + 512) / 1024;
                let img_lbl = vexel_i18n::t("ux.clip_image_png");
                (format!("{img_lbl}: {name}"), format!("{kb} KiB"))
            }
        }
    }

    pub fn matches_query(&self, q: &str) -> bool {
        // Full Unicode lowercasing: "äpfel" has to find "Äpfel".
        let q = q.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        match &self.content {
            ClipContent::Text { text } => text.to_lowercase().contains(&q),
            ClipContent::Image { path, .. } => {
                // Only match whole image keywords (or prefixes >= 3 chars) so single letters like "a"/"e"
                // don't pollute normal text searches with every screenshot in history!
                let kw_match = q.len() >= 3
                    && ["bild", "image", "png", "screenshot"]
                        .iter()
                        .any(|kw| kw.starts_with(&q));
                kw_match || path.to_string_lossy().to_ascii_lowercase().contains(&q)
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

pub fn state_dir() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("vexel");
        }
    }
    let home = env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/state/vexel")
}

pub fn store_path() -> PathBuf {
    state_dir().join("clipboard.json")
}

pub fn volatile_store_path() -> PathBuf {
    if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("vexel-clipboard.json");
        }
    }
    PathBuf::from("/tmp").join(format!("vexel-clipboard{}.json", current_uid_suffix()))
}

/// `clip.kdl`, re-parsed only when its mtime changes. A single `--ingest-*` run used to parse
/// the KDL file three times; the long-running picker still sees settings changes.
fn clip_cfg() -> ClipAppConfig {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(Option<SystemTime>, ClipAppConfig)>> = Mutex::new(None);
    let mtime = vexel_protocol::app_config_path("clip")
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_mtime, cfg)) = guard.as_ref() {
        if *cached_mtime == mtime {
            return cfg.clone();
        }
    }
    let cfg = ClipAppConfig::load();
    *guard = Some((mtime, cfg.clone()));
    cfg
}

/// Exclusive advisory lock serializing read-modify-write cycles on the history file.
/// The WM may run several `vexel-clip --ingest-*` processes concurrently; without the lock
/// they could each load the same old history and the last writer would drop the others'
/// entries. Released when the returned file is dropped.
pub fn lock_store() -> Option<fs::File> {
    use std::os::fd::AsRawFd;
    let path = volatile_store_path().with_extension("lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
        .ok()?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return None;
    }
    Some(file)
}

pub fn active_store_path() -> PathBuf {
    let cfg = clip_cfg();
    if cfg.persist_history {
        store_path()
    } else {
        volatile_store_path()
    }
}

pub fn images_dir() -> PathBuf {
    let cfg = clip_cfg();
    if cfg.persist_history {
        state_dir().join("clip-imgs")
    } else if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("vexel-clip-imgs");
        }
        PathBuf::from("/tmp").join(format!("vexel-clip-imgs{}", current_uid_suffix()))
    } else {
        PathBuf::from("/tmp").join(format!("vexel-clip-imgs{}", current_uid_suffix()))
    }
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
    pub fn load() -> Self {
        let path = active_store_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut store) = serde_json::from_str::<ClipStore>(&raw) {
                store.sort_entries();
                return store;
            }
        }
        Self {
            next_id: 1,
            entries: Vec::new(),
        }
    }

    pub fn save(&self) {
        let cfg = clip_cfg();
        let path = if cfg.persist_history {
            let _ = fs::remove_file(volatile_store_path());
            store_path()
        } else {
            let _ = fs::remove_file(store_path());
            volatile_store_path()
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
            if cfg.persist_history {
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        // Compact JSON: the file is rewritten on every copy and can hold up to
        // 500 x 512 KiB of text, so pretty-printing only cost time and disk.
        if let Ok(json) = serde_json::to_string(self) {
            let tmp = path.with_extension(format!("{}.json.tmp", std::process::id()));
            if write_private_file(&tmp, json.as_bytes()).is_ok() && fs::rename(&tmp, &path).is_err()
            {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn apply_history_limit(&mut self, max_history: usize) {
        let limit = max_history.clamp(10, 500);
        self.sort_entries();
        while self.entries.len() > limit {
            if let Some(idx) = self.entries.iter().rposition(|e| !e.pinned) {
                let removed = self.entries.remove(idx);
                if let ClipContent::Image { path, .. } = removed.content {
                    remove_image_files(&path);
                }
            } else {
                break;
            }
        }
        self.save();
    }

    pub fn sort_entries(&mut self) {
        self.entries.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.created_unix.cmp(&a.created_unix))
                .then_with(|| b.id.cmp(&a.id))
        });
    }

    pub fn push_text(&mut self, text: String) -> bool {
        if text.trim().is_empty() || text.len() > MAX_TEXT_BYTES {
            return false;
        }
        let h = hash_bytes(text.as_bytes());
        if let Some(existing) = self.entries.iter_mut().find(|e| {
            e.hash == h
                && matches!(&e.content, ClipContent::Text { text: existing_text } if existing_text == &text)
        }) {
            existing.created_unix = unix_now();
            self.sort_entries();
            return true;
        }
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        self.entries.insert(
            0,
            ClipEntry {
                id,
                hash: h,
                created_unix: unix_now(),
                pinned: false,
                content: ClipContent::Text { text },
            },
        );
        self.trim_and_sort();
        true
    }

    pub fn push_png(&mut self, png_bytes: &[u8]) -> bool {
        if png_bytes.len() < 16 || png_bytes.len() > MAX_PNG_BYTES {
            return false;
        }
        let h = hash_bytes(png_bytes);
        if let Some(existing) = self.entries.iter_mut().find(|e| {
            e.hash == h
                && matches!(&e.content, ClipContent::Image { bytes_len, .. } if *bytes_len == png_bytes.len())
        }) {
            existing.created_unix = unix_now();
            self.sort_entries();
            return true;
        }
        let dir = images_dir();
        let _ = fs::create_dir_all(&dir);
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        let path = dir.join(format!("clip-{id}.png"));
        // Ids restart after a store reset: never pair this image with an older
        // image's thumbnail if making the new one fails.
        let _ = fs::remove_file(crate::thumb::thumb_path(&path));
        if write_private_file(&path, png_bytes).is_err() {
            return false;
        }
        // Pre-scaled thumbnail for the popup (decoding a 4K PNG there costs 50-150 ms).
        if let Some(t) = crate::thumb::make_from_png(png_bytes) {
            let _ = write_private_file(&crate::thumb::thumb_path(&path), &crate::thumb::encode(&t));
        }
        self.entries.insert(
            0,
            ClipEntry {
                id,
                hash: h,
                created_unix: unix_now(),
                pinned: false,
                content: ClipContent::Image {
                    path,
                    bytes_len: png_bytes.len(),
                },
            },
        );
        self.trim_and_sort();
        true
    }

    pub fn toggle_pin(&mut self, id: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.pinned = !e.pinned;
        }
        self.sort_entries();
        self.save();
    }

    pub fn delete(&mut self, id: u64) {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            let removed = self.entries.remove(pos);
            if let ClipContent::Image { path, .. } = removed.content {
                remove_image_files(&path);
            }
            self.save();
        }
    }

    pub fn clear_unpinned(&mut self) {
        let mut keep = Vec::new();
        for e in self.entries.drain(..) {
            if e.pinned {
                keep.push(e);
            } else if let ClipContent::Image { path, .. } = e.content {
                remove_image_files(&path);
            }
        }
        self.entries = keep;
        self.save();
    }

    fn trim_and_sort(&mut self) {
        let limit = clip_cfg().max_history.clamp(10, 500);
        self.sort_entries();
        while self.entries.len() > limit {
            if let Some(idx) = self.entries.iter().rposition(|e| !e.pinned) {
                let removed = self.entries.remove(idx);
                if let ClipContent::Image { path, .. } = removed.content {
                    remove_image_files(&path);
                }
            } else {
                break;
            }
        }
    }
}

pub fn restore_to_clipboard(entry: &ClipEntry) -> bool {
    // Primary path: ask vexel-wm directly via IPC to set compositor-owned Wayland selection!
    // Zero helper windows, zero focus-stealing, persists after popup closes!
    let method = match &entry.content {
        ClipContent::Text { text } => vexel_protocol::IpcMethod::SetClipboard {
            text: Some(text.clone()),
            png_path: None,
        },
        ClipContent::Image { path, .. } => vexel_protocol::IpcMethod::SetClipboard {
            text: None,
            png_path: Some(path.display().to_string()),
        },
    };
    let sock = vexel_protocol::ipc::default_socket_path();
    if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
        let req = vexel_protocol::IpcRequest::new(1, method);
        if let Ok(line) = serde_json::to_string(&req) {
            if writeln!(stream, "{line}").is_ok() && stream.flush().is_ok() {
                let mut resp_line = String::new();
                let mut reader = BufReader::new(stream);
                if reader.read_line(&mut resp_line).is_ok() {
                    if let Ok(resp) =
                        serde_json::from_str::<vexel_protocol::IpcResponse>(&resp_line)
                    {
                        if resp.error.is_none() {
                            return true;
                        }
                    }
                }
            }
        }
    }

    // Fallback when running outside vexel-wm
    match &entry.content {
        ClipContent::Text { text } => {
            let Ok(mut child) = Command::new("wl-copy")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            true
        }
        ClipContent::Image { path, .. } => {
            let Ok(bytes) = fs::read(path) else {
                return false;
            };
            let Ok(mut child) = Command::new("wl-copy")
                .args(["--type", "image/png"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&bytes);
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_ignores_case_beyond_ascii() {
        let mut store = ClipStore {
            next_id: 1,
            entries: Vec::new(),
        };
        assert!(store.push_text("Äpfel und Öl kaufen".into()));
        let entry = &store.entries[0];
        assert!(entry.matches_query("äpfel"));
        assert!(entry.matches_query("ÖL"));
        assert!(entry.matches_query("  Kaufen "));
        assert!(!entry.matches_query("birnen"));
    }

    #[test]
    fn deduplicates_pins_and_clears_unpinned() {
        let mut store = ClipStore {
            next_id: 1,
            entries: Vec::new(),
        };
        assert!(store.push_text("hello world".into()));
        assert!(store.push_text("second item".into()));
        assert!(store.push_text("hello world".into()));
        assert_eq!(store.entries.len(), 2);

        let id = store.entries[1].id;
        store.entries[1].pinned = true;
        store.sort_entries();
        assert!(store.entries[0].pinned);
        assert_eq!(store.entries[0].id, id);

        store.entries.retain(|e| e.pinned);
        assert_eq!(store.entries.len(), 1);
    }
}
