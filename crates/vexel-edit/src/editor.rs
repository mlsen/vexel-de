use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::syntax::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitLineMark {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone)]
pub struct ProjectEntry {
    pub path: PathBuf,
    pub rel_name: String,
    pub is_dir: bool,
    pub depth: usize,
}

/// The files and folders of a project, each folder followed by what is in it.
#[derive(Debug, Default)]
pub struct ProjectTree {
    pub entries: Vec<ProjectEntry>,
    /// There is more than was asked for; what is missing is the deepest.
    pub cut: bool,
    /// Folders that could not be read.
    pub unreadable: usize,
}

/// What a search through the project found, and what it did not look at.
#[derive(Debug, Default)]
pub struct SearchResult {
    pub hits: Vec<ProjectHit>,
    /// The search ended with the last hit it had room for.
    pub more_hits: bool,
    /// The project was too big to look at all of it.
    pub cut: bool,
    /// Text files that are too big, and files and folders that could not be read.
    pub skipped: usize,
}

/// How far a search through the project goes.
#[derive(Debug, Clone, Copy)]
pub struct SearchLimits {
    pub entries: usize,
    pub hits: usize,
    pub file_bytes: u64,
    pub time: std::time::Duration,
}

impl Default for SearchLimits {
    /// Enough for large projects. The limits are for a home folder or a network drive that
    /// is taken for a project because a file in it was opened.
    fn default() -> Self {
        Self {
            entries: 50_000,
            hits: 500,
            file_bytes: 8 * 1024 * 1024,
            time: std::time::Duration::from_secs(15),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProjectHit {
    pub path: PathBuf,
    pub rel_path: String,
    pub line_idx: usize,
    pub preview: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VimMode {
    Normal,
    Insert,
    Visual,
    VisualLine,
    Command,
    Search,
}

impl VimMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Visual => "VISUAL",
            Self::VisualLine => "V-LINE",
            Self::Command => "COMMAND",
            Self::Search => "SEARCH",
        }
    }
}

/// Where the keys of the arrow and page block take the cursor, alike in all modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Left,
    Right,
    WordPrev,
    WordNext,
    Up,
    Down,
    PageUp,
    PageDown,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
}

/// What a file looked like when the buffer last read or wrote it. Another program that
/// writes the file changes its time or size; one that replaces it (write a temporary file,
/// rename it over the old one) changes the inode. A change of permissions changes none of
/// them: it is no change of the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
}

impl DiskStamp {
    fn of(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
        }
    }
}

/// What another program did to the file of a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskChange {
    /// Other content: written, replaced, or created where there was no file.
    Modified,
    /// The file is gone.
    Deleted,
}

/// Why saving would destroy something the user has not seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveConflict {
    /// Another program changed the buffer's own file since it was read or written.
    Changed,
    /// The new name belongs to another file.
    Exists,
}

/// How a file turns text into bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Encoding {
    #[default]
    Utf8,
    /// Older Western text files; Latin-1 is the same but for some rare control characters.
    Windows1252,
}

/// What Windows-1252 has at 0x80..=0x9f. The five bytes it leaves undefined stand for
/// themselves, so that every file comes out of the editor as it went in.
const WINDOWS_1252_HIGH: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

impl Encoding {
    /// The text of a file; `None` if the bytes are no text.
    fn decode(bytes: Vec<u8>) -> Option<(String, Self)> {
        // UTF-16 without a BOM can be valid UTF-8 bytes with a NUL after each letter.
        if bytes.contains(&0) {
            return None;
        }
        match String::from_utf8(bytes) {
            Ok(text) => Some((text, Self::Utf8)),
            Err(e) => {
                let bytes = e.as_bytes();
                // Images, archives, programs, UTF-16.
                let binary = |b: &u8| *b < 0x20 && !b"\t\n\r\x0c\x1b".contains(b);
                if bytes.iter().any(binary) {
                    return None;
                }
                let text = bytes
                    .iter()
                    .map(|&b| match b {
                        0x80..=0x9f => WINDOWS_1252_HIGH[usize::from(b - 0x80)],
                        _ => char::from(b),
                    })
                    .collect();
                Some((text, Self::Windows1252))
            }
        }
    }

    /// Fall back to the original UTF-8 bytes for characters outside Windows-1252.
    fn encode(self, text: String) -> (Vec<u8>, Self) {
        if self == Self::Windows1252 {
            let bytes: Option<Vec<_>> = text
                .chars()
                .map(|ch| match u32::from(ch) {
                    code @ (0..=0x7f | 0xa0..=0xff) => u8::try_from(code).ok(),
                    _ => WINDOWS_1252_HIGH
                        .iter()
                        .position(|&c| c == ch)
                        .map(|i| 0x80 + i as u8),
                })
                .collect();
            if let Some(bytes) = bytes {
                return (bytes, self);
            }
        }
        (text.into_bytes(), Self::Utf8)
    }
}

#[derive(Debug, Clone, Copy, Default)]
enum FinalNewline {
    /// New files end in a newline once there is text.
    #[default]
    IfNotEmpty,
    /// Also keep a file whose entire content is a single line ending.
    Always,
    Missing,
}

/// Part of the text for undo purposes: a reload may change all three.
#[derive(Debug, Clone, Copy, Default)]
struct FileFormat {
    encoding: Encoding,
    crlf: bool,
    final_newline: FinalNewline,
}

/// A file as read from disk.
struct Loaded {
    format: FileFormat,
    lines: Vec<String>,
    stamp: DiskStamp,
}

fn open_error(path: &Path, reason: &str) -> String {
    vexel_i18n::tf(
        "edit.err_open",
        &[("path", &path.display().to_string()), ("error", reason)],
    )
}

/// Opening a FIFO must not make the editor wait for a writer before we can check
/// the file type. Also cap the read itself: files can grow or report a size of zero.
fn open_source(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

fn read_limited(file: impl Read, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// Reads `path`; `None` if there is no such file (yet).
fn read_file(path: &Path) -> Result<Option<Loaded>, String> {
    const MAX_EDIT_FILE_BYTES: u64 = 64 * 1024 * 1024;
    let read_err = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::PermissionDenied => {
            open_error(path, &vexel_i18n::t("edit.err_no_permission"))
        }
        std::io::ErrorKind::IsADirectory => open_error(path, &vexel_i18n::t("edit.err_is_folder")),
        std::io::ErrorKind::FileTooLarge => open_error(path, &vexel_i18n::t("edit.err_too_big")),
        _ => open_error(path, &e.to_string()),
    };
    let file = match open_source(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(read_err(e)),
    };
    // Taken before reading: whoever writes while we read is noticed afterwards.
    let meta = file.metadata().map_err(read_err)?;
    if meta.is_dir() {
        return Err(open_error(path, &vexel_i18n::t("edit.err_is_folder")));
    }
    if !meta.is_file() {
        return Err(open_error(path, &vexel_i18n::t("edit.err_binary")));
    }
    if meta.len() > MAX_EDIT_FILE_BYTES {
        return Err(open_error(path, &vexel_i18n::t("edit.err_too_big")));
    }
    let bytes = read_limited(file, MAX_EDIT_FILE_BYTES).map_err(read_err)?;
    let Some((raw, encoding)) = Encoding::decode(bytes) else {
        return Err(open_error(path, &vexel_i18n::t("edit.err_binary")));
    };
    // `lines()` drops the line endings: remember what the file used, so
    // saving does not rewrite every line of a Windows file (or add a final
    // line break the file never had).
    let (n_crlf, n_lf) = (raw.matches("\r\n").count(), raw.matches('\n').count());
    let mut lines: Vec<String> = raw.lines().map(str::to_string).collect();
    if lines.is_empty() {
        lines.push(String::new());
    }
    Ok(Some(Loaded {
        format: FileFormat {
            encoding,
            crlf: n_crlf > 0 && n_crlf * 2 >= n_lf,
            final_newline: match raw.as_str() {
                "\n" | "\r\n" => FinalNewline::Always,
                s if !s.is_empty() && !s.ends_with('\n') => FinalNewline::Missing,
                _ => FinalNewline::IfNotEmpty,
            },
        },
        lines,
        stamp: DiskStamp::of(&meta),
    }))
}

/// How many cells of the screen `ch` takes at cell `at` of its line: a tab reaches to the
/// next tab stop, CJK characters and emoji take two, combining marks none of their own.
pub fn char_cells(ch: char, at: usize, tab_width: usize) -> usize {
    match ch {
        '\t' => {
            let tab_width = tab_width.max(1);
            tab_width - at % tab_width
        }
        _ => unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1),
    }
}

/// What the user does to the text key by key. Runs of one kind are undone together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Type,
    Erase,
}

/// Where the text has the word searched for, good for one revision of the text.
#[derive(Debug, Clone)]
struct SearchMatches {
    revision: u64,
    query: String,
    /// Rows with matches, and how many there are up to and including the row.
    up_to_row: Vec<(usize, usize)>,
}

/// Undo state. Lines are shared (`Arc<str>`) with the previous snapshot wherever they are
/// unchanged, so a snapshot costs one pointer per line plus only the lines that actually
/// changed, instead of a deep copy of the whole buffer.
#[derive(Debug, Clone)]
struct UndoSnapshot {
    format: FileFormat,
    lines: Vec<Arc<str>>,
    row: usize,
    col: usize,
    /// Approximate unique memory of this snapshot (pointer array + newly allocated lines).
    cost: usize,
}

#[derive(Debug, Clone)]
pub struct EditorBuffer {
    pub path: Option<PathBuf>,
    pub lang: Language,
    pub lines: Vec<String>,
    pub row: usize,
    pub col: usize,
    pub scroll_row: usize,
    /// In cells, not characters: what is left of it is out of view.
    pub scroll_col: usize,
    pub modified: bool,

    /// Standard (CUA) editing instead of Vim's modes, see [`Self::set_cua`].
    cua: bool,
    pub mode: VimMode,
    pub pending_op: Option<char>, // 'd', 'y', 'g'
    pub visual_anchor: Option<(usize, usize)>,
    pub register: String,
    pub register_linewise: bool,

    pub command_buf: String,
    pub search_query: String,
    pub relative_numbers: bool,
    pub show_numbers: bool,
    /// Distance of the tab stops, and the spaces of one indentation level.
    pub tab_width: usize,
    pub trim_trailing_whitespace: bool,
    pub git_marks: HashMap<usize, GitLineMark>,

    /// Counts the changes of `lines`.
    revision: u64,
    search_matches: RefCell<Option<SearchMatches>>,
    undo_stack: VecDeque<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    /// Sum of `cost` over `undo_stack`.
    undo_bytes: usize,
    /// Lines of the most recent snapshot, used to share unchanged lines with the next one.
    shared_lines: Vec<Arc<str>>,
    saved_undo_depth: Option<usize>,
    /// The newest undo step belongs to the edit in progress. Cleared where the text must
    /// stay reachable as it is (saved, undone): the next edit takes a new step.
    undo_open: bool,
    last_cua_undo: Option<(std::time::Instant, usize, EditKind)>,
    format: FileFormat,
    /// The file as the buffer last read or wrote it; `None` if there was no file.
    disk: Option<DiskStamp>,
    /// A change by another program that the user has not dealt with: shown as a bar
    /// above the text until they reload, save or dismiss it.
    pub disk_notice: Option<DiskChange>,
    /// The state of the file the user dismissed the bar for (`Some(None)`: gone). The bar
    /// stays away until the file changes again; saving still asks.
    disk_dismissed: Option<Option<DiskStamp>>,
    /// The file was deleted: the text only exists in this buffer.
    disk_missing: bool,
}

impl EditorBuffer {
    pub fn new_empty() -> Self {
        Self {
            path: None,
            lang: Language::Plain,
            lines: vec![String::new()],
            row: 0,
            col: 0,
            scroll_row: 0,
            scroll_col: 0,
            modified: false,
            cua: false,
            mode: VimMode::Normal,
            pending_op: None,
            visual_anchor: None,
            register: String::new(),
            register_linewise: false,
            command_buf: String::new(),
            search_query: String::new(),
            relative_numbers: true,
            show_numbers: true,
            tab_width: 4,
            trim_trailing_whitespace: false,
            git_marks: HashMap::new(),
            revision: 0,
            search_matches: RefCell::new(None),
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            undo_bytes: 0,
            shared_lines: Vec::new(),
            saved_undo_depth: Some(0),
            undo_open: false,
            last_cua_undo: None,
            format: FileFormat::default(),
            disk: None,
            disk_notice: None,
            disk_dismissed: None,
            disk_missing: false,
        }
    }

    /// Switches between standard and Vim editing.
    pub fn set_cua(&mut self, cua: bool) {
        if self.cua == cua {
            return;
        }
        self.clear_selection();
        self.cua = cua;
        if cua && self.mode == VimMode::Normal {
            self.mode = VimMode::Insert;
        } else if !cua && self.mode == VimMode::Insert {
            self.mode = VimMode::Normal;
        }
        self.clamp_cursor();
    }

    pub fn from_file(path: PathBuf) -> Result<Self, String> {
        let mut buf = Self::new_empty();
        buf.lang = Language::from_path(Some(&path));
        if let Some(loaded) = read_file(&path)? {
            buf.take_loaded(loaded);
        }
        buf.path = Some(path);
        buf.refresh_git_diff();
        Ok(buf)
    }

    fn take_loaded(&mut self, loaded: Loaded) {
        self.lines = loaded.lines;
        self.revision += 1;
        self.format = loaded.format;
        self.set_disk(Some(loaded.stamp));
    }

    /// The buffer and the file agree again, as of `stamp`.
    fn set_disk(&mut self, stamp: Option<DiskStamp>) {
        self.disk = stamp;
        self.disk_notice = None;
        self.disk_dismissed = None;
        self.disk_missing = false;
    }

    /// Compares the file with what the buffer read or wrote last, and returns the state
    /// of the file along with the verdict. Untitled buffers have nothing to compare; a
    /// file that cannot be looked at (a folder on the way lost its permissions) counts
    /// as unchanged, saving reports the real error.
    fn probe_disk(&self) -> (Option<DiskChange>, Option<DiskStamp>) {
        let Some(path) = self.path.as_ref() else {
            return (None, None);
        };
        match fs::metadata(path) {
            Ok(meta) => {
                let now = Some(DiskStamp::of(&meta));
                ((now != self.disk).then_some(DiskChange::Modified), now)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (self.disk.map(|_| DiskChange::Deleted), None)
            }
            Err(_) => (None, self.disk),
        }
    }

    /// What another program did to the file since the buffer read or wrote it.
    pub fn disk_change(&self) -> Option<DiskChange> {
        self.probe_disk().0
    }

    /// What saving (`path`: under this name) would overwrite without the user knowing.
    pub fn save_conflict(&self, path: Option<&Path>) -> Option<SaveConflict> {
        match path {
            Some(p) if self.path.as_deref() != Some(p) => {
                let meta = fs::metadata(p).ok()?;
                // A folder cannot be overwritten, saving reports that. The same file
                // spelled differently (`./a`, a link) holds what the buffer last saw.
                (!meta.is_dir() && Some(DiskStamp::of(&meta)) != self.disk)
                    .then_some(SaveConflict::Exists)
            }
            // A deleted file is simply written again: there is nothing of anyone's to lose.
            _ => {
                (self.disk_change() == Some(DiskChange::Modified)).then_some(SaveConflict::Changed)
            }
        }
    }

    /// Looks at the file and keeps [`Self::disk_notice`] up to date. Returns the change
    /// if there is one the user has not dismissed.
    pub fn check_disk(&mut self) -> Option<DiskChange> {
        let (change, now) = self.probe_disk();
        self.disk_missing = change == Some(DiskChange::Deleted);
        if change.is_none() {
            // Unchanged, or back as it was.
            self.disk_notice = None;
            self.disk_dismissed = None;
        } else if self.disk_dismissed == Some(now) {
            self.disk_notice = None;
        } else {
            self.disk_dismissed = None;
            self.disk_notice = change;
        }
        self.disk_notice
    }

    /// The user does not want to hear about the current state of the file again.
    pub fn dismiss_disk_notice(&mut self) {
        self.disk_dismissed = Some(self.probe_disk().1);
        self.disk_notice = None;
    }

    /// Closing the buffer would lose text: it has edits, or its file was deleted.
    pub fn has_unsaved_text(&self) -> bool {
        self.modified || self.disk_missing
    }

    /// Replaces the text with the file's. One undo step brings the old text back.
    pub fn reload(&mut self) -> Result<String, String> {
        let Some(path) = self.path.clone() else {
            return Err(vexel_i18n::t("edit.err_no_filename"));
        };
        let Some(loaded) = read_file(&path)? else {
            return Err(vexel_i18n::tf(
                "edit.err_reload_missing",
                &[("path", &path.display().to_string())],
            ));
        };
        self.push_undo();
        self.take_loaded(loaded);
        self.modified = false;
        self.saved_undo_depth = Some(self.undo_stack.len());
        self.undo_open = false;
        self.clear_selection();
        self.refresh_git_diff();
        Ok(vexel_i18n::tf(
            "edit.reloaded",
            &[("path", &path.display().to_string())],
        ))
    }

    pub fn display_name(&self) -> String {
        let untitled = vexel_i18n::t("ux.edit_untitled");
        let base = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or(&untitled);
        if self.modified {
            format!("{base} [+]")
        } else {
            base.to_string()
        }
    }

    /// Writes the text to its file, or to `new_path`, which is the buffer's file from then on.
    pub fn save(&mut self, new_path: Option<PathBuf>) -> Result<String, String> {
        let Some(path) = new_path.or_else(|| self.path.clone()) else {
            return Err(vexel_i18n::t("edit.err_no_filename"));
        };
        let (bytes, encoding) = self.format.encoding.encode(self.file_content());
        write_file(&path, &bytes)?;
        // Not before: after a failed save the buffer is what it was.
        let converted = encoding != self.format.encoding;
        self.format.encoding = encoding;
        if self.path.as_ref() != Some(&path) {
            self.lang = Language::from_path(Some(&path));
            self.path = Some(path.clone());
        }
        if self.trim_trailing_whitespace {
            for line in &mut self.lines {
                line.truncate(without_trailing_whitespace(line).len());
            }
            self.revision += 1;
            self.clamp_cursor();
        }
        let written = self.saved(&path);
        Ok(if converted {
            vexel_i18n::tf(
                "edit.written_as_utf8",
                &[("path", &path.display().to_string())],
            )
        } else {
            written
        })
    }

    /// The encoding of the file if it is not UTF-8.
    pub fn old_encoding(&self) -> Option<&'static str> {
        match self.format.encoding {
            Encoding::Utf8 => None,
            Encoding::Windows1252 => Some("Windows-1252"),
        }
    }

    /// The buffer as file content, with the line endings the file came with.
    fn file_content(&self) -> String {
        let eol = if self.format.crlf { "\r\n" } else { "\n" };
        let mut content = String::with_capacity(self.lines.iter().map(|l| l.len() + 2).sum());
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                content.push_str(eol);
            }
            content.push_str(if self.trim_trailing_whitespace {
                without_trailing_whitespace(line)
            } else {
                line
            });
        }
        let add_newline = match self.format.final_newline {
            FinalNewline::Always => true,
            FinalNewline::IfNotEmpty => !content.is_empty(),
            FinalNewline::Missing => false,
        };
        if add_newline {
            content.push_str(eol);
        }
        content
    }

    /// Bookkeeping after the content reached the disk; returns the status line.
    fn saved(&mut self, path: &Path) -> String {
        // Our own write is not a change by another program.
        self.set_disk(fs::metadata(path).ok().map(|m| DiskStamp::of(&m)));
        self.modified = false;
        self.saved_undo_depth = Some(self.undo_stack.len());
        self.undo_open = false;
        self.refresh_git_diff();
        vexel_i18n::tf(
            "edit.written_lines",
            &[
                ("path", &path.display().to_string()),
                ("lines", &self.lines.len().to_string()),
            ],
        )
    }

    pub fn line_char_len(&self, row: usize) -> usize {
        self.lines.get(row).map(|l| l.chars().count()).unwrap_or(0)
    }

    fn byte_idx(line: &str, char_col: usize) -> usize {
        line.char_indices()
            .nth(char_col)
            .map(|(b, _)| b)
            .unwrap_or(line.len())
    }

    /// Where the cursor of a line with `len` characters ends: behind the last one while
    /// writing (always in standard mode), on it in Vim's other modes.
    fn last_col(&self, len: usize) -> usize {
        if self.cua || self.mode == VimMode::Insert {
            len
        } else {
            len.saturating_sub(1)
        }
    }

    pub fn clamp_cursor(&mut self) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.row = self.row.min(self.lines.len() - 1);
        let len = self.line_char_len(self.row);
        let max_col = self.last_col(len);
        self.col = self.col.min(max_col);
    }

    pub fn ensure_visible(&mut self, vis_rows: usize, vis_cols: usize) {
        let vr = vis_rows.max(1);
        let vc = vis_cols.max(8);
        if self.row < self.scroll_row {
            self.scroll_row = self.row;
        } else if self.row >= self.scroll_row + vr {
            self.scroll_row = self.row + 1 - vr;
        }
        let cell = self.cell_of(self.row, self.col);
        // Of a wide character both cells, of a tab the first.
        let under_cursor = self.lines[self.row].chars().nth(self.col);
        let end = cell
            + match under_cursor {
                Some('\t') | None => 1,
                Some(ch) => char_cells(ch, cell, self.tab_width).max(1),
            };
        if cell < self.scroll_col {
            self.scroll_col = cell;
        } else if end > self.scroll_col + vc {
            self.scroll_col = end - vc;
        }
    }

    /// The cell of the screen, counted from the start of the line, where character `col`
    /// of `row` begins.
    fn cell_of(&self, row: usize, col: usize) -> usize {
        self.lines.get(row).map_or(0, |line| {
            line.chars()
                .take(col)
                .fold(0, |at, ch| at + char_cells(ch, at, self.tab_width))
        })
    }

    /// The character of `row` that covers `cell`, or the length of the line behind its end.
    fn col_of_cell(&self, row: usize, cell: usize) -> usize {
        let Some(line) = self.lines.get(row) else {
            return 0;
        };
        let (mut at, mut col) = (0, 0);
        for ch in line.chars() {
            at += char_cells(ch, at, self.tab_width);
            if cell < at {
                break;
            }
            col += 1;
        }
        col
    }

    /// Where a click on `cell` of `row` puts the cursor. The standard cursor stands
    /// between characters: behind one that is hit in its right half (a tab, say).
    pub fn col_for_click(&self, row: usize, cell: usize) -> usize {
        let row = row.min(self.lines.len().saturating_sub(1));
        let col = self.col_of_cell(row, cell);
        if self.cua && col < self.line_char_len(row) {
            let (start, end) = (self.cell_of(row, col), self.cell_of(row, col + 1));
            if 2 * (cell - start) >= end - start && end - start > 1 {
                return col + 1;
            }
        }
        col
    }

    pub fn push_undo(&mut self) {
        if let Some(d) = self.saved_undo_depth {
            if self.undo_stack.len() < d {
                self.saved_undo_depth = None;
            }
        }
        let snap = self.make_snapshot();
        self.push_undo_snapshot(snap);
        self.redo_stack.clear();
        self.last_cua_undo = None;
        self.undo_open = true;
    }

    /// The text changed. Every edit ends here.
    fn touch(&mut self) {
        self.modified = true;
        self.revision += 1;
    }

    fn push_undo_snapshot(&mut self, snap: UndoSnapshot) {
        const MAX_UNDO_BYTES: usize = 32 * 1024 * 1024;
        self.undo_bytes += snap.cost;
        self.undo_stack.push_back(snap);
        while self.undo_stack.len() > 200
            || (self.undo_stack.len() > 8 && self.undo_bytes > MAX_UNDO_BYTES)
        {
            let Some(removed) = self.undo_stack.pop_front() else {
                break;
            };
            self.undo_bytes = self.undo_bytes.saturating_sub(removed.cost);
            self.saved_undo_depth = self.saved_undo_depth.and_then(|d| d.checked_sub(1));
        }
    }

    fn pop_undo_snapshot(&mut self) -> Option<UndoSnapshot> {
        let snap = self.undo_stack.pop_back()?;
        self.undo_bytes = self.undo_bytes.saturating_sub(snap.cost);
        Some(snap)
    }

    /// Snapshot of the current buffer that shares every line equal to the previous snapshot's
    /// common prefix/suffix (typical edits touch a handful of lines).
    fn make_snapshot(&mut self) -> UndoSnapshot {
        let prev = &self.shared_lines;
        let (n, m) = (self.lines.len(), prev.len());
        let mut pre = 0;
        while pre < n && pre < m && *prev[pre] == *self.lines[pre] {
            pre += 1;
        }
        let mut suf = 0;
        while suf < n - pre && suf < m - pre && *prev[m - 1 - suf] == *self.lines[n - 1 - suf] {
            suf += 1;
        }
        let mut lines: Vec<Arc<str>> = Vec::with_capacity(n);
        lines.extend_from_slice(&prev[..pre]);
        let mut new_bytes = 0usize;
        for l in &self.lines[pre..n - suf] {
            new_bytes += l.len() + 16;
            lines.push(Arc::from(l.as_str()));
        }
        lines.extend_from_slice(&prev[m - suf..]);
        self.shared_lines = lines.clone();
        UndoSnapshot {
            format: self.format,
            cost: n * std::mem::size_of::<Arc<str>>() + new_bytes + 64,
            lines,
            row: self.row,
            col: self.col,
        }
    }

    fn restore_snapshot(&mut self, snap: UndoSnapshot) {
        self.format = snap.format;
        self.lines = snap.lines.iter().map(|l| l.to_string()).collect();
        self.revision += 1;
        self.row = snap.row;
        self.col = snap.col;
        self.shared_lines = snap.lines;
    }

    /// Makes sure the text as it is now can be brought back, before a key changes it.
    ///
    /// Vim: one step per visit to INSERT mode, the command that starts it takes the
    /// snapshot. Standard: runs of typing or of erasing on one row, cut at pauses and at
    /// `boundary`, instead of a snapshot per key.
    fn begin_edit(&mut self, kind: EditKind, boundary: bool) {
        let now = std::time::Instant::now();
        let same_run = !boundary
            && self.last_cua_undo.is_some_and(|(t, row, k)| {
                k == kind
                    && row == self.row
                    && now.duration_since(t) < std::time::Duration::from_millis(650)
            });
        if !self.undo_open || (self.cua && !same_run) {
            self.push_undo();
        }
        self.last_cua_undo = Some((now, self.row, kind));
    }

    /// Text that comes from the keyboard.
    pub fn type_text(&mut self, txt: &str) {
        if self.delete_selection() {
            // One step for replacing the selection and what is typed on after that.
            self.last_cua_undo = Some((std::time::Instant::now(), self.row, EditKind::Type));
        } else {
            self.begin_edit(EditKind::Type, txt.chars().any(char::is_whitespace));
        }
        self.insert_str(txt);
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.pop_undo_snapshot() else {
            return false;
        };
        let cur = self.make_snapshot();
        self.redo_stack.push(cur);
        self.restore_snapshot(prev);
        self.clear_selection();
        self.modified = self.saved_undo_depth != Some(self.undo_stack.len());
        self.undo_open = false;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let cur = self.make_snapshot();
        self.push_undo_snapshot(cur);
        self.restore_snapshot(next);
        self.clear_selection();
        self.modified = self.saved_undo_depth != Some(self.undo_stack.len());
        self.undo_open = false;
        true
    }

    /// Inserts possibly-multiline text verbatim at the cursor without triggering auto-indent
    /// or per-line undo snapshots. Caller should call `push_undo()` once before invoking.
    fn insert_raw_multiline(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let parts: Vec<&str> = normalized.split('\n').collect();
        if parts.len() <= 1 {
            self.insert_str(parts.first().copied().unwrap_or(""));
            return;
        }
        let b = Self::byte_idx(&self.lines[self.row], self.col);
        let tail = self.lines[self.row].split_off(b);
        self.lines[self.row].push_str(parts[0]);
        let last = parts[parts.len() - 1];
        // All at once: line by line everything below would move down each time.
        let below = parts[1..parts.len() - 1]
            .iter()
            .map(|part| (*part).to_string())
            .chain([format!("{last}{tail}")]);
        self.lines.splice(self.row + 1..self.row + 1, below);
        self.row += parts.len() - 1;
        self.col = last.chars().count();
        self.touch();
    }

    pub fn select_all(&mut self) {
        self.visual_anchor = Some((0, 0));
        self.row = self.lines.len().saturating_sub(1);
        self.mode = VimMode::Visual;
        self.move_line_end();
    }

    /// Selects the word at `col` of `row` (double click).
    pub fn select_word(&mut self, row: usize, col: usize) {
        self.row = row.min(self.lines.len().saturating_sub(1));
        let (first, last) = self.word_bounds_at(self.row, col);
        self.visual_anchor = Some((self.row, first));
        self.mode = VimMode::Visual;
        self.col = if self.cua { last + 1 } else { last };
        self.clamp_cursor();
    }

    /// Selects `row` (triple click): in Vim as a line, in standard mode its text.
    pub fn select_line(&mut self, row: usize) {
        self.row = row.min(self.lines.len().saturating_sub(1));
        self.col = 0;
        self.visual_anchor = Some((self.row, 0));
        if self.cua {
            self.mode = VimMode::Visual;
            self.move_line_end();
        } else {
            self.mode = VimMode::VisualLine;
        }
    }

    fn word_bounds_at(&self, row: usize, col: usize) -> (usize, usize) {
        let Some(line) = self.lines.get(row) else {
            return (0, 0);
        };
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            return (0, 0);
        }
        let c = col.min(chars.len() - 1);
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        let target = is_word(chars[c]);
        let mut c0 = c;
        let mut c1 = c;
        while c0 > 0 && !chars[c0 - 1].is_whitespace() && is_word(chars[c0 - 1]) == target {
            c0 -= 1;
        }
        while c1 + 1 < chars.len()
            && !chars[c1 + 1].is_whitespace()
            && is_word(chars[c1 + 1]) == target
        {
            c1 += 1;
        }
        (c0, c1)
    }

    /// `(current, total)` search matches. Called on every frame while searching: the text
    /// is only gone through again after a change, for the cursor just its own line.
    pub fn search_match_stats(&self) -> (usize, usize) {
        if self.search_query.is_empty() {
            return (0, 0);
        }
        let q = self.search_query.to_ascii_lowercase();
        let q = q.as_bytes();
        let mut cache = self.search_matches.borrow_mut();
        let valid = |m: &SearchMatches| m.revision == self.revision && m.query == self.search_query;
        let matches = match cache.take().filter(valid) {
            Some(matches) => cache.insert(matches),
            None => {
                let mut total = 0;
                let mut up_to_row = Vec::new();
                for (row, line) in self.lines.iter().enumerate() {
                    let found = match_offsets(line, q).count();
                    if found > 0 {
                        total += found;
                        up_to_row.push((row, total));
                    }
                }
                cache.insert(SearchMatches {
                    revision: self.revision,
                    query: self.search_query.clone(),
                    up_to_row,
                })
            }
        };
        let total = matches.up_to_row.last().map_or(0, |&(_, n)| n);
        let rows_above = matches
            .up_to_row
            .partition_point(|&(row, _)| row < self.row);
        let above = match rows_above {
            0 => 0,
            n => matches.up_to_row[n - 1].1,
        };
        // Matches up to the cursor: those that do not begin behind it.
        let on_line = self.lines.get(self.row).map_or(0, |line| {
            let behind_cursor = Self::byte_idx(line, self.col + 1);
            match_offsets(line, q)
                .take_while(|&at| at < behind_cursor)
                .count()
        });
        (above + on_line, total)
    }

    // ---- Motions ----

    /// Moves the cursor by a key; with `select` the selection follows it. Without, the
    /// selection ends, except in Vim's visual modes, where every motion extends it.
    pub fn navigate(&mut self, nav: Nav, select: bool, page: usize) {
        if select {
            if self.visual_anchor.is_none() {
                self.visual_anchor = Some((self.row, self.col));
                self.mode = VimMode::Visual;
            }
        } else if self.cua || self.mode == VimMode::Insert {
            self.clear_selection();
        }
        match nav {
            Nav::Left => self.move_left(),
            Nav::Right => self.move_right(),
            Nav::WordPrev => self.move_word_prev(),
            Nav::WordNext => self.move_word_next(),
            Nav::Up => self.move_up(1),
            Nav::Down => self.move_down(1),
            Nav::PageUp => self.move_up(page),
            Nav::PageDown => self.move_down(page),
            Nav::LineStart => self.move_line_start(),
            Nav::LineEnd => self.move_line_end(),
            Nav::DocStart => {
                self.row = 0;
                self.col = 0;
            }
            Nav::DocEnd => {
                self.row = self.lines.len().saturating_sub(1);
                self.move_line_end();
            }
        }
    }

    pub fn move_left(&mut self) {
        self.col = self.col.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.line_char_len(self.row);
        if self.col < self.last_col(len) {
            self.col += 1;
        }
    }

    pub fn move_up(&mut self, n: usize) {
        self.move_to_row(self.row.saturating_sub(n));
    }

    pub fn move_down(&mut self, n: usize) {
        self.move_to_row((self.row + n).min(self.lines.len().saturating_sub(1)));
    }

    /// Straight up or down as seen on the screen, whatever the lines are indented with.
    fn move_to_row(&mut self, row: usize) {
        let cell = self.cell_of(self.row, self.col);
        self.row = row;
        self.col = self.col_of_cell(row, cell);
        self.clamp_cursor();
    }

    pub fn move_line_start(&mut self) {
        self.col = 0;
    }

    pub fn move_first_non_blank(&mut self) {
        if let Some(line) = self.lines.get(self.row) {
            self.col = line.chars().take_while(|c| c.is_whitespace()).count();
        }
        self.clamp_cursor();
    }

    pub fn move_line_end(&mut self) {
        let len = self.line_char_len(self.row);
        self.col = self.last_col(len);
    }

    pub fn move_word_next(&mut self) {
        let line: Vec<char> = self.lines[self.row].chars().collect();
        let mut c = self.col;
        if c >= line.len() {
            if self.row + 1 < self.lines.len() {
                self.row += 1;
                self.col = 0;
                self.move_first_non_blank();
            }
            return;
        }
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        let start_w = is_word(line[c]);
        while c < line.len() && !line[c].is_whitespace() && is_word(line[c]) == start_w {
            c += 1;
        }
        while c < line.len() && line[c].is_whitespace() {
            c += 1;
        }
        if c >= line.len() && self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
            self.move_first_non_blank();
        } else {
            self.col = c.min(self.last_col(line.len()));
        }
    }

    pub fn move_word_prev(&mut self) {
        let line: Vec<char> = self.lines[self.row].chars().collect();
        if self.col == 0 {
            if self.row > 0 {
                self.row -= 1;
                self.move_line_end();
            }
            return;
        }
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        // From behind the last character it is the one to look at first.
        let mut c = self.col.min(line.len()).saturating_sub(1);
        if line.is_empty() {
            self.col = 0;
            return;
        }
        while c > 0 && line[c].is_whitespace() {
            c -= 1;
        }
        let target_w = is_word(line[c]);
        while c > 0 && !line[c - 1].is_whitespace() && is_word(line[c - 1]) == target_w {
            c -= 1;
        }
        self.col = c;
    }

    pub fn move_word_end(&mut self) {
        let line: Vec<char> = self.lines[self.row].chars().collect();
        if line.is_empty() {
            return;
        }
        let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
        let mut c = (self.col + 1).min(line.len() - 1);
        while c + 1 < line.len() && line[c].is_whitespace() {
            c += 1;
        }
        let target_w = is_word(line[c]);
        while c + 1 < line.len() && !line[c + 1].is_whitespace() && is_word(line[c + 1]) == target_w
        {
            c += 1;
        }
        self.col = c;
    }

    // ---- Insert / Editing operations ----
    fn insert_str(&mut self, txt: &str) {
        if txt.is_empty() {
            return;
        }
        let b = Self::byte_idx(&self.lines[self.row], self.col);
        self.lines[self.row].insert_str(b, txt);
        self.col += txt.chars().count();
        self.touch();
    }

    /// Whether this file is indented with tabs: make insists on them, other files go on
    /// the way they began.
    fn uses_tabs(&self) -> bool {
        const LINES_TO_LOOK_AT: usize = 5_000;
        let name = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(name.as_str(), "makefile" | "gnumakefile") || name.ends_with(".mk") {
            return true;
        }
        let (mut tabs, mut spaces) = (0, 0);
        for line in self.lines.iter().take(LINES_TO_LOOK_AT) {
            tabs += usize::from(line.starts_with('\t'));
            spaces += usize::from(line.starts_with("  "));
        }
        tabs > spaces || (tabs == spaces && name.ends_with(".go"))
    }

    /// One level of indentation.
    fn indent_unit(&self) -> String {
        if self.uses_tabs() {
            "\t".into()
        } else {
            " ".repeat(self.tab_width.max(1))
        }
    }

    /// The Tab key.
    pub fn type_tab(&mut self) {
        let indent = self.indent_unit();
        self.type_text(&indent);
    }

    pub fn insert_newline_autoindent(&mut self) {
        self.push_undo();
        let line = &self.lines[self.row];
        let mut indent: String = line
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();
        let b = Self::byte_idx(line, self.col);
        let head_trimmed = line[..b].trim_end();
        if matches!(head_trimmed.chars().last(), Some('{' | ':' | '(' | '[')) {
            indent.push_str(&self.indent_unit());
        }
        let tail = self.lines[self.row].split_off(b);
        let new_line = format!("{indent}{tail}");
        self.row += 1;
        self.col = indent.chars().count();
        self.lines.insert(self.row, new_line);
        self.touch();
    }

    /// Finds the matching `()`, `[]`, or `{}` partner for the bracket under the cursor.
    pub fn find_matching_bracket(&self) -> Option<(usize, usize)> {
        self.find_matching_bracket_within(usize::MAX)
    }

    /// Like [`Self::find_matching_bracket`], but gives up after scanning about `budget` bytes
    /// of text. The renderer asks on every frame; without a limit an unmatched bracket in a
    /// large file meant a scan to the end of the buffer per frame.
    pub fn find_matching_bracket_within(&self, mut budget: usize) -> Option<(usize, usize)> {
        let line = self.lines.get(self.row)?;
        if line.len() > budget {
            return None;
        }
        let ch = line.chars().nth(self.col)?;
        let (target, forward) = match ch {
            '(' => (')', true),
            '[' => (']', true),
            '{' => ('}', true),
            ')' => ('(', false),
            ']' => ('[', false),
            '}' => ('{', false),
            _ => return None,
        };
        let mut depth = 0i32;
        if forward {
            for r in self.row..self.lines.len() {
                let cost = self.lines[r].len() + 1;
                if cost > budget {
                    return None;
                }
                budget -= cost;
                let start_c = if r == self.row { self.col } else { 0 };
                for (c, cur) in self.lines[r].chars().enumerate().skip(start_c) {
                    if cur == ch {
                        depth += 1;
                    } else if cur == target {
                        depth -= 1;
                        if depth == 0 {
                            return Some((r, c));
                        }
                    }
                }
            }
        } else {
            for r in (0..=self.row).rev() {
                let line = &self.lines[r];
                let cost = line.len() + 1;
                if cost > budget {
                    return None;
                }
                budget -= cost;
                // Walk backwards from the cursor (own row) or the line end without copying
                // the line into a `Vec<char>`.
                let (head, last_c) = if r == self.row {
                    let end = Self::byte_idx(line, self.col) + ch.len_utf8();
                    (&line[..end.min(line.len())], self.col)
                } else {
                    let n = line.chars().count();
                    if n == 0 {
                        continue;
                    }
                    (line.as_str(), n - 1)
                };
                for (i, cur) in head.chars().rev().enumerate() {
                    if cur == ch {
                        depth += 1;
                    } else if cur == target {
                        depth -= 1;
                        if depth == 0 {
                            return Some((r, last_c - i));
                        }
                    }
                }
            }
        }
        None
    }

    pub fn jump_matching_bracket(&mut self) -> bool {
        if let Some((r, c)) = self.find_matching_bracket() {
            self.row = r;
            self.col = c;
            self.clamp_cursor();
            true
        } else {
            false
        }
    }

    pub fn refresh_git_diff(&mut self) {
        self.git_marks.clear();
        let Some(ref path) = self.path else {
            return;
        };
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let Ok(out) = Command::new("git")
            .current_dir(if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir
            })
            .args(["diff", "-U0", "--no-color", "--"])
            // git runs in the folder of the file: a relative path would start there again.
            .arg(name)
            .output()
        else {
            return;
        };
        if out.status.success() {
            self.git_marks = parse_git_diff_hunks(&String::from_utf8_lossy(&out.stdout));
        }
    }

    pub fn backspace(&mut self) {
        if self.col > 0 {
            self.begin_edit(EditKind::Erase, false);
            let b0 = Self::byte_idx(&self.lines[self.row], self.col - 1);
            let b1 = Self::byte_idx(&self.lines[self.row], self.col);
            self.lines[self.row].replace_range(b0..b1, "");
            self.col -= 1;
            self.touch();
        } else if self.row > 0 {
            self.push_undo();
            let cur = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.line_char_len(self.row);
            self.lines[self.row].push_str(&cur);
            self.touch();
        }
    }

    pub fn delete_char_under_cursor(&mut self) {
        let len = self.line_char_len(self.row);
        if self.col < len {
            self.push_undo();
            let b0 = Self::byte_idx(&self.lines[self.row], self.col);
            let b1 = Self::byte_idx(&self.lines[self.row], self.col + 1);
            self.register = self.lines[self.row][b0..b1].to_string();
            self.register_linewise = false;
            self.lines[self.row].replace_range(b0..b1, "");
            self.touch();
            self.clamp_cursor();
        }
    }

    pub fn delete_current_line(&mut self) {
        self.push_undo();
        let removed = self.lines.remove(self.row);
        self.register = removed.clone();
        self.register_linewise = true;
        copy_to_wayland_clipboard(&removed);
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.touch();
        self.clamp_cursor();
    }

    pub fn yank_current_line(&mut self) -> bool {
        let line = self.lines[self.row].clone();
        self.register = line.clone();
        self.register_linewise = true;
        copy_to_wayland_clipboard(&line)
    }

    pub fn join_lines(&mut self) {
        if self.row + 1 >= self.lines.len() {
            return;
        }
        self.clear_selection();
        self.push_undo();
        let next = self.lines.remove(self.row + 1);
        let trimmed = next.trim_start();
        if !self.lines[self.row].is_empty() && !trimmed.is_empty() {
            self.lines[self.row].push(' ');
        }
        self.lines[self.row].push_str(trimmed);
        self.touch();
    }

    pub fn open_line_below(&mut self) {
        self.push_undo();
        let indent: String = self.lines[self.row]
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();
        self.row += 1;
        self.col = indent.chars().count();
        self.lines.insert(self.row, indent);
        self.enter_insert();
        self.touch();
    }

    pub fn open_line_above(&mut self) {
        self.push_undo();
        let indent: String = self.lines[self.row]
            .chars()
            .take_while(|&c| c == ' ' || c == '\t')
            .collect();
        self.col = indent.chars().count();
        self.lines.insert(self.row, indent);
        self.enter_insert();
        self.touch();
    }

    pub fn paste_register(&mut self, before: bool) {
        let text = if !self.register.is_empty() {
            self.register.clone()
        } else if let Some(sys) = read_wayland_clipboard() {
            sys
        } else {
            return;
        };
        self.clear_selection();
        self.push_undo();
        if self.register_linewise {
            let at = if before { self.row } else { self.row + 1 }.min(self.lines.len());
            let mut new_lines: Vec<String> = text.lines().map(str::to_string).collect();
            if new_lines.is_empty() {
                new_lines.push(String::new());
            }
            self.lines.splice(at..at, new_lines);
            self.row = at;
            self.move_first_non_blank();
        } else {
            let len = self.line_char_len(self.row);
            let insert_col = if before {
                self.col
            } else {
                (self.col + 1).min(len)
            };
            let b = Self::byte_idx(&self.lines[self.row], insert_col);
            let mut parts = text.split('\n');
            if let Some(first) = parts.next() {
                let tail = self.lines[self.row].split_off(b);
                self.lines[self.row].push_str(first);
                let mut rest: Vec<String> = parts.map(str::to_string).collect();
                if let Some(last) = rest.last_mut() {
                    self.col = last.chars().count();
                    last.push_str(&tail);
                    let below = self.row + 1;
                    self.row += rest.len();
                    self.lines.splice(below..below, rest);
                } else {
                    self.col = insert_col + first.chars().count().saturating_sub(1);
                    self.lines[self.row].push_str(&tail);
                }
            }
        }
        self.touch();
        self.clamp_cursor();
    }

    /// The selected text from its first character to behind its last one (which may be
    /// behind the end of the line). Vim's cursor stands on a character and selects it;
    /// the standard cursor stands between two, so there may be nothing in between.
    pub fn selection(&self) -> Option<((usize, usize), (usize, usize))> {
        let anchor = self.visual_anchor?;
        let cur = (self.row, self.col);
        let (start, end) = if anchor <= cur {
            (anchor, cur)
        } else {
            (cur, anchor)
        };
        if self.cua {
            return (start != end).then_some((start, end));
        }
        Some((start, (end.0, end.1 + 1)))
    }

    /// The cursor stands between two characters instead of on one.
    pub fn has_bar_cursor(&self) -> bool {
        match self.mode {
            VimMode::Insert => true,
            VimMode::Visual | VimMode::VisualLine => self.cua,
            _ => false,
        }
    }

    /// Vim's INSERT mode. A selection ends here: the first key would replace it.
    pub fn enter_insert(&mut self) {
        self.clear_selection();
        self.mode = VimMode::Insert;
    }

    /// Drops the selection, not the selected text.
    pub fn clear_selection(&mut self) {
        self.visual_anchor = None;
        if matches!(self.mode, VimMode::Visual | VimMode::VisualLine) {
            self.mode = if self.cua {
                VimMode::Insert
            } else {
                VimMode::Normal
            };
        }
        self.clamp_cursor();
    }

    /// Removes the selected text to put something else in its place, and leaves the
    /// clipboard alone. `false` if nothing was selected.
    pub fn delete_selection(&mut self) -> bool {
        let selected = self.selection().is_some();
        if selected {
            self.push_undo();
            self.remove_selected_text();
        }
        self.clear_selection();
        selected
    }

    /// Text from the clipboard, in place of the selection if there is one.
    pub fn paste_text(&mut self, text: &str) {
        if !self.delete_selection() {
            self.push_undo();
        }
        self.insert_raw_multiline(text);
    }

    /// Vim deletes into its own register even without a system clipboard.
    pub fn yank_or_delete_visual(&mut self, delete: bool) -> bool {
        self.transfer_selection(delete, false, copy_to_wayland_clipboard)
    }

    /// Ctrl+X and Ctrl+C require the actual clipboard. Keep the selection for
    /// another attempt if the compositor and the fallback both failed.
    pub fn copy_selection(&mut self, cut: bool) -> bool {
        self.transfer_selection(cut, true, copy_to_wayland_clipboard)
    }

    fn transfer_selection(
        &mut self,
        delete: bool,
        require_copy: bool,
        copy: impl FnOnce(&str) -> bool,
    ) -> bool {
        let Some(((r0, c0), (r1, c1))) = self.selection() else {
            return false;
        };
        let linewise = self.mode == VimMode::VisualLine;
        let text = if linewise {
            self.lines[r0..=r1].join("\n")
        } else {
            let b0 = Self::byte_idx(&self.lines[r0], c0);
            let b1 = Self::byte_idx(&self.lines[r1], c1);
            if r0 == r1 {
                self.lines[r0][b0..b1].to_string()
            } else {
                let mut out = self.lines[r0][b0..].to_string();
                for line in &self.lines[r0 + 1..r1] {
                    out.push('\n');
                    out.push_str(line);
                }
                out.push('\n');
                out.push_str(&self.lines[r1][..b1]);
                out
            }
        };
        let copied = copy(&text);
        if !copied && require_copy {
            return false;
        }
        if delete {
            self.push_undo();
            self.remove_selected_text();
        }
        self.register = text;
        self.register_linewise = linewise;
        self.clear_selection();
        copied
    }

    fn remove_selected_text(&mut self) {
        let Some(((r0, c0), (r1, c1))) = self.selection() else {
            return;
        };
        if self.mode == VimMode::VisualLine {
            self.lines.drain(r0..=r1);
            if self.lines.is_empty() {
                self.lines.push(String::new());
            }
            self.row = r0.min(self.lines.len() - 1);
            self.col = 0;
        } else {
            let b0 = Self::byte_idx(&self.lines[r0], c0);
            let b1 = Self::byte_idx(&self.lines[r1], c1);
            let tail = self.lines[r1].split_off(b1);
            self.lines[r0].truncate(b0);
            self.lines[r0].push_str(&tail);
            self.lines.drain(r0 + 1..=r1);
            self.row = r0;
            self.col = c0;
        }
        self.touch();
    }

    pub fn search_next(&mut self, forward: bool) -> bool {
        let q = self.search_query.to_ascii_lowercase();
        if q.is_empty() {
            return false;
        }
        let total = self.lines.len();
        if total == 0 {
            return false;
        }
        // Check remaining matches on the current line first (so `n`/`N` never skips same-line matches!)
        let cur_lower = self.lines[self.row].to_ascii_lowercase();
        if forward {
            let cur_byte = cur_lower
                .char_indices()
                .nth(self.col.saturating_add(1))
                .map(|(i, _)| i)
                .unwrap_or(cur_lower.len());
            if cur_byte < cur_lower.len() {
                if let Some(rel) = cur_lower[cur_byte..].find(&q) {
                    let char_col = cur_lower[..cur_byte + rel].chars().count();
                    self.col = char_col;
                    self.clamp_cursor();
                    return true;
                }
            }
        } else {
            let cur_byte = cur_lower
                .char_indices()
                .nth(self.col)
                .map(|(i, _)| i)
                .unwrap_or(cur_lower.len());
            if cur_byte > 0 {
                if let Some(byte_pos) = cur_lower[..cur_byte].rfind(&q) {
                    let char_col = cur_lower[..byte_pos].chars().count();
                    self.col = char_col;
                    self.clamp_cursor();
                    return true;
                }
            }
        }
        for step in 1..=total {
            let r = if forward {
                (self.row + step) % total
            } else {
                (self.row + total - (step % total)) % total
            };
            let lower = self.lines[r].to_ascii_lowercase();
            let found = if forward {
                lower.find(&q)
            } else {
                lower.rfind(&q)
            };
            if let Some(byte_pos) = found {
                let char_col = lower[..byte_pos].chars().count();
                self.row = r;
                self.col = char_col;
                self.clamp_cursor();
                return true;
            }
        }
        false
    }
}

fn copy_to_wayland_clipboard(text: &str) -> bool {
    if cfg!(test) {
        return true;
    }
    if !vexel_ui::widgets::set_wm_clipboard(Some(text), None) {
        return vexel_protocol::sys::wl_copy(text.as_bytes(), None);
    }
    // The WM owns the selection now. Do not block editing on the history
    // store's lock, and always reap the helper.
    if text.len() <= 512 * 1024 {
        let bytes = text.as_bytes().to_vec();
        let _ = std::thread::Builder::new()
            .name("vexel-edit-history".into())
            .spawn(move || {
                let clip_bin = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("vexel-clip")))
                    .filter(|p| p.exists())
                    .unwrap_or_else(|| PathBuf::from("vexel-clip"));
                if let Ok(mut child) = Command::new(clip_bin)
                    .arg("--ingest-text")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(&bytes);
                    }
                    let _ = child.wait();
                }
            });
    }
    true
}

pub fn parse_git_diff_hunks(diff: &str) -> HashMap<usize, GitLineMark> {
    let mut marks = HashMap::new();
    for line in diff.lines() {
        let Some(rest) = line.strip_prefix("@@ -") else {
            continue;
        };
        let Some(header) = rest.split(" @@").next() else {
            continue;
        };
        let mut parts = header.split_whitespace();
        let Some(old_part) = parts.next() else {
            continue;
        };
        let Some(new_part) = parts.next().and_then(|s| s.strip_prefix('+')) else {
            continue;
        };
        let old_count: usize = old_part
            .split_once(',')
            .and_then(|(_, c)| c.parse().ok())
            .unwrap_or(1);
        let (new_start, new_count): (usize, usize) = match new_part.split_once(',') {
            Some((s, c)) => (s.parse().unwrap_or(1), c.parse().unwrap_or(1)),
            None => (new_part.parse().unwrap_or(1), 1),
        };
        if new_count == 0 {
            marks.insert(new_start.saturating_sub(1), GitLineMark::Deleted);
        } else {
            let kind = if old_count == 0 {
                GitLineMark::Added
            } else {
                GitLineMark::Modified
            };
            for offset in 0..new_count {
                let row = new_start.saturating_sub(1) + offset;
                marks.insert(row, kind);
            }
        }
    }
    marks
}

const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".cache", "dist", "build"];

/// Lists the project level by level until `max_entries`, so that a large folder does not
/// push out what is next to it. `stop` ends it early.
pub fn scan_project_files(root: &Path, max_entries: usize, stop: &dyn Fn() -> bool) -> ProjectTree {
    let mut tree = ProjectTree::default();
    let mut found: Vec<ProjectEntry> = Vec::new();
    // What each folder holds, as indices into `found`; the last is the project folder.
    let mut inside: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    let mut folders: VecDeque<Option<usize>> = VecDeque::from([None]);
    'scan: while let Some(folder) = folders.pop_front() {
        let (dir, depth) = match folder {
            Some(i) => (found[i].path.clone(), found[i].depth + 1),
            None => (root.to_path_buf(), 0),
        };
        if stop() {
            tree.cut = true;
            break;
        }
        let Ok(listing) = fs::read_dir(dir) else {
            tree.unreadable += 1;
            continue;
        };
        let mut items: Vec<(bool, String, PathBuf)> = listing
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') && name != ".gitignore" {
                    return None;
                }
                // Not followed if it is a symlink (prevents infinite symlink cycles)
                let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                if is_dir && SKIP_DIRS.contains(&name.as_str()) {
                    return None;
                }
                Some((is_dir, name, e.path()))
            })
            .collect();
        items.sort_by_cached_key(|(is_dir, name, _)| (!is_dir, name.to_lowercase()));
        for (is_dir, name, path) in items {
            if found.len() >= max_entries {
                tree.cut = true;
                break 'scan;
            }
            let rel_name = path
                .strip_prefix(root)
                .ok()
                .and_then(|p| p.to_str())
                .map(str::to_string)
                .unwrap_or(name);
            let index = found.len();
            found.push(ProjectEntry {
                path,
                rel_name,
                is_dir,
                depth,
            });
            inside.entry(folder).or_default().push(index);
            if is_dir {
                folders.push_back(Some(index));
            }
        }
    }

    let mut found: Vec<Option<ProjectEntry>> = found.into_iter().map(Some).collect();
    let mut next: Vec<usize> = inside.remove(&None).unwrap_or_default();
    next.reverse();
    while let Some(index) = next.pop() {
        tree.entries.extend(found[index].take());
        if let Some(children) = inside.remove(&Some(index)) {
            next.extend(children.into_iter().rev());
        }
    }
    tree
}

/// Case-insensitive line search over the project. Runs on a worker thread; `cancelled` is
/// checked between files so a newer query aborts a stale one quickly.
pub fn search_project(
    root: &Path,
    query: &str,
    limits: SearchLimits,
    cancelled: &dyn Fn() -> bool,
) -> SearchResult {
    let mut result = SearchResult::default();
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return result;
    }
    let started = std::time::Instant::now();
    let stop = || cancelled() || started.elapsed() >= limits.time;
    let tree = scan_project_files(root, limits.entries, &stop);
    result.cut = tree.cut;
    result.skipped = tree.unreadable;
    for entry in tree.entries.iter().filter(|e| !e.is_dir) {
        if stop() {
            result.cut = true;
            break;
        }
        let content = match read_for_search(&entry.path, limits.file_bytes) {
            Ok(Some(content)) => content,
            Ok(None) => continue,
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        for (idx, line) in content.lines().enumerate() {
            if !line.to_ascii_lowercase().contains(&q) {
                continue;
            }
            if result.hits.len() >= limits.hits {
                result.more_hits = true;
                return result;
            }
            result.hits.push(ProjectHit {
                path: entry.path.clone(),
                rel_path: entry.rel_name.clone(),
                line_idx: idx,
                preview: line.trim().chars().take(72).collect(),
            });
        }
    }
    result
}

/// The text of a project file; `None` if it has none (pictures, programs, pipes, links to
/// nowhere), an error if there is text that cannot be searched.
fn read_for_search(path: &Path, max_bytes: u64) -> std::io::Result<Option<String>> {
    let meta = match fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        meta => meta?,
    };
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > max_bytes {
        let mut head = Vec::new();
        open_source(path)?.take(8 * 1024).read_to_end(&mut head)?;
        if head.contains(&0) {
            return Ok(None);
        }
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    Ok(Encoding::decode(read_limited(open_source(path)?, max_bytes)?).map(|(text, _)| text))
}

pub fn read_wayland_clipboard() -> Option<String> {
    vexel_ui::read_clipboard_text()
}

fn without_trailing_whitespace(line: &str) -> &str {
    line.trim_end_matches([' ', '\t'])
}

/// Writes `content` to `path`. A failed write (disk full, power cut) leaves the old file
/// untouched wherever a new file can take its place unnoticed: same owner, group, rights.
fn write_file(path: &Path, content: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let write_err =
        |e: std::io::Error| vexel_i18n::tf("edit.err_write", &[("error", &e.to_string())]);
    let target = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path).map_err(write_err)?,
        _ => path.to_path_buf(),
    };
    let old = fs::metadata(&target).ok();
    if let Some(meta) = &old {
        if meta.is_dir() {
            return Err(vexel_i18n::t("edit.err_is_folder"));
        }
        if !meta.is_file() {
            return Err(vexel_i18n::t("edit.err_binary"));
        }
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    // Replacing the file by a rename would hand a file of another user to us and
    // cut it off from its other hard links: such files are written in place.
    let keep_inode = old
        .as_ref()
        .is_some_and(|m| m.is_file() && (m.nlink() > 1 || m.uid() != unsafe { libc::geteuid() }));
    if keep_inode {
        return write_in_place(&target, content).map_err(write_err);
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    if old.is_some() {
        // Nobody else reads it before it has the rights of the old file.
        options.mode(0o600);
    }
    // The target name itself may already take NAME_MAX bytes. Never unlink
    // another save's temporary file or a user file that happens to match.
    let mut n = 0u64;
    let (tmp, mut file) = loop {
        let tmp = target.with_file_name(format!(".vexel-edit.{}.{n}.tmp", std::process::id()));
        n += 1;
        if tmp == target {
            continue;
        }
        match options.open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            // The folder takes no new files (not ours, /sys, a bind-mounted single
            // file) but the file itself may be writable.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && old.is_some() => {
                return write_in_place(&target, content).map_err(write_err);
            }
            Err(e) => return Err(write_err(e)),
        }
    };
    // Synced before the rename: after a power cut the name must not point at an
    // empty file.
    if let Err(e) = file.write_all(content).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(write_err(e));
    }
    if let Some(old) = &old {
        // A group we are not in, attributes we may not set: only the old file has them.
        if take_over_attributes(&target, old, &file).is_err() {
            let _ = fs::remove_file(&tmp);
            return write_in_place(&target, content).map_err(write_err);
        }
    }
    drop(file);
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        vexel_i18n::tf("edit.err_rename", &[("error", &e.to_string())])
    })
}

/// Gives `new` the group, access list, further attributes and permissions of the file `old`
/// (whose metadata is `meta`), so that it can take its place.
fn take_over_attributes(old: &Path, meta: &fs::Metadata, new: &fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    const ACL: &std::ffi::CStr = c"system.posix_acl_access";

    let fd = new.as_raw_fd();
    let check = |ret: libc::c_int| match ret {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    };
    if new.metadata()?.gid() != meta.gid() {
        check(unsafe { libc::fchown(fd, libc::uid_t::MAX, meta.gid()) })?;
    }

    let old = std::ffi::CString::new(old.as_os_str().as_bytes())?;
    // SAFETY: the buffer has the length passed along; without one only a size is returned.
    let names = read_sized(|buf, len| unsafe { libc::listxattr(old.as_ptr(), buf.cast(), len) })?;
    let mut has_acl = false;
    for name in names.split_inclusive(|&b| b == 0) {
        let name = std::ffi::CStr::from_bytes_with_nul(name).map_err(std::io::Error::other)?;
        // Labels of the security modules are theirs to set.
        if name.to_bytes().starts_with(b"security.") {
            continue;
        }
        let value = read_sized(|buf, len| unsafe {
            libc::getxattr(old.as_ptr(), name.as_ptr(), buf.cast(), len)
        })?;
        check(unsafe {
            libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0)
        })?;
        has_acl |= name == ACL;
    }
    if !has_acl {
        // The folder may give new files a list the old one does not have. No list, no harm.
        unsafe { libc::fremovexattr(fd, ACL.as_ptr()) };
    }
    // Last: the calls above may change them.
    new.set_permissions(meta.permissions())
}

/// Calls a function of the `listxattr` kind: first for the size, then for the data. Empty
/// where the file system has no such attributes.
fn read_sized(call: impl Fn(*mut u8, usize) -> libc::ssize_t) -> std::io::Result<Vec<u8>> {
    let size = call(std::ptr::null_mut(), 0);
    let mut data = vec![0; usize::try_from(size).unwrap_or(0)];
    let read = if size > 0 {
        call(data.as_mut_ptr(), data.len())
    } else {
        size
    };
    match usize::try_from(read) {
        Ok(read) => {
            data.truncate(read);
            Ok(data)
        }
        Err(_) => match std::io::Error::last_os_error() {
            e if e.raw_os_error() == Some(libc::ENOTSUP) => Ok(Vec::new()),
            e => Err(e),
        },
    }
}

/// Overwrites `path` itself (same inode: owner, hard links and permissions stay).
fn write_in_place(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    f.write_all(content)?;
    f.sync_all()
}

/// Where `query_lower` begins in `line`, matches do not overlap.
fn match_offsets<'a>(line: &'a str, query_lower: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        let at = find_ascii_ci(line.as_bytes(), query_lower, from)?;
        from = at + query_lower.len();
        Some(at)
    })
}

/// Byte offset of the first ASCII-case-insensitive match of `needle_lower` (already lowercase)
/// in `hay` at or after `from`. Matches start on char boundaries because the needle's first
/// byte is never a UTF-8 continuation byte.
pub(crate) fn find_ascii_ci(hay: &[u8], needle_lower: &[u8], from: usize) -> Option<usize> {
    if needle_lower.is_empty()
        || hay.len() < needle_lower.len()
        || from > hay.len() - needle_lower.len()
    {
        return None;
    }
    (from..=hay.len() - needle_lower.len()).find(|&i| {
        hay[i..i + needle_lower.len()]
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::tokenize_line;

    #[test]
    fn search_stats_case_insensitive_without_allocation() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = vec!["Foo foo FOO".into(), "äfoo".into(), "bar".into()];
        buf.search_query = "foo".into();
        buf.row = 1;
        buf.col = 1;
        assert_eq!(buf.search_match_stats(), (4, 4));
        buf.row = 0;
        buf.col = 4;
        assert_eq!(buf.search_match_stats(), (2, 4));
        assert_eq!(find_ascii_ci(b"abc", b"abcd", 0), None);
    }

    fn save_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vexel-edit-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saving_keeps_line_endings_and_the_missing_final_newline() {
        let dir = save_dir("eol");
        for (name, raw) in [
            ("win.txt", "eins\r\nzwei\r\n"),
            ("win-open.txt", "eins\r\nzwei"),
            ("unix.txt", "eins\nzwei\n"),
            ("open.txt", "eins\nzwei"),
            ("blank-end.txt", "eins\n\n"),
            ("empty.txt", ""),
            ("blank.txt", "\n"),
            ("blank-win.txt", "\r\n"),
            ("two-blanks.txt", "\n\n"),
            ("bom.txt", "\u{feff}ä\n"),
        ] {
            let path = dir.join(name);
            fs::write(&path, raw).unwrap();
            let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
            buf.save(None).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), raw, "{name}");
        }
        // An edit keeps the style too.
        let path = dir.join("win.txt");
        let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
        buf.lines.push("drei".into());
        buf.save(None).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "eins\r\nzwei\r\ndrei\r\n"
        );
        // No temp file stays behind.
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_accepts_long_names_and_never_steals_a_neighbours_temp_file() {
        let dir = save_dir("name");
        let pid = std::process::id();
        let stale = dir.join(format!(".note.vexel-edit.{pid}.tmp"));
        let collision = dir.join(format!(".vexel-edit.{pid}.0.tmp"));
        for file in [&stale, &collision] {
            fs::write(file, "keep").unwrap();
        }
        for path in [dir.join("note"), dir.join("x".repeat(255))] {
            write_file(&path, b"text").unwrap();
            write_file(&path, b"saved").unwrap();
            assert_eq!(fs::read(path).unwrap(), b"saved");
        }
        for file in [&stale, &collision] {
            assert_eq!(fs::read(file).unwrap(), b"keep");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_keeps_hard_links_symlinks_and_permissions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = save_dir("inode");
        let (file, hard, soft) = (dir.join("a.sh"), dir.join("hard"), dir.join("soft"));
        fs::write(&file, "old\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).unwrap();
        fs::hard_link(&file, &hard).unwrap();
        std::os::unix::fs::symlink(&file, &soft).unwrap();

        let mut buf = EditorBuffer::from_file(soft.clone()).unwrap();
        buf.lines = vec!["new".into()];
        buf.save(None).unwrap();
        assert!(fs::symlink_metadata(&soft)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&hard).unwrap(), "new\n");
        let meta = fs::metadata(&file).unwrap();
        assert_eq!(meta.nlink(), 2);
        assert_eq!(meta.permissions().mode() & 0o777, 0o750);

        // A writable file in a folder that takes no new files is written in place.
        if unsafe { libc::geteuid() } != 0 {
            let locked = dir.join("locked");
            fs::create_dir_all(&locked).unwrap();
            let f = locked.join("conf");
            fs::write(&f, "a\n").unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
            let mut buf = EditorBuffer::from_file(f.clone()).unwrap();
            buf.lines = vec!["b".into()];
            let res = buf.save(None);
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            res.unwrap();
            assert_eq!(fs::read_to_string(&f).unwrap(), "b\n");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_under_a_new_name_changes_nothing() {
        let dir = save_dir("failed-save");
        let own = dir.join("main.rs");
        fs::write(&own, "fn a() {}   \n").unwrap();
        let mut buf = EditorBuffer::from_file(own.clone()).unwrap();
        buf.trim_trailing_whitespace = true;
        // The "folder" is a file: nothing can be written there.
        assert!(buf.save(Some(own.join("x.txt"))).is_err());
        assert_eq!(buf.path.as_ref(), Some(&own));
        assert_eq!(buf.lang, Language::Rust);
        assert_eq!(buf.lines, ["fn a() {}   "]);
        // The next save goes to the buffer's own file.
        buf.save(None).unwrap();
        assert_eq!(fs::read_to_string(&own).unwrap(), "fn a() {}\n");
        assert_eq!(buf.lines, ["fn a() {}"]);
        let _ = fs::remove_dir_all(&dir);
    }

    fn xattr(path: &Path, name: &std::ffi::CStr) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        read_sized(|buf, len| unsafe {
            libc::getxattr(path.as_ptr(), name.as_ptr(), buf.cast(), len)
        })
        .unwrap_or_default()
    }

    /// `false` where the file system of the test does not know the attribute.
    fn set_xattr(path: &Path, name: &std::ffi::CStr, value: &[u8]) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        0 == unsafe {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        }
    }

    /// An access list as the kernel takes it: version 2, then tag, rights and id each.
    /// The owner reads and writes, so does the user `uid`, everyone else gets nothing.
    fn acl_for(uid: u32) -> Vec<u8> {
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, rights, id) in [
            (0x01u16, 6u16, u32::MAX),
            (0x02, 6, uid),
            (0x04, 0, u32::MAX),
            (0x10, 6, u32::MAX),
            (0x20, 0, u32::MAX),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(rights.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        acl
    }

    #[test]
    fn saving_keeps_group_access_list_and_attributes() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        const ACL: &std::ffi::CStr = c"system.posix_acl_access";
        const DEFAULT_ACL: &std::ffi::CStr = c"system.posix_acl_default";
        const NOTE: &std::ffi::CStr = c"user.note";
        let dir = save_dir("attributes");
        let save = |path: &Path| {
            let mut buf = EditorBuffer::from_file(path.to_path_buf()).unwrap();
            buf.lines = vec!["new".into()];
            buf.save(None).unwrap();
            assert_eq!(fs::read_to_string(path).unwrap(), "new\n");
        };

        // A group of ours that new files do not get.
        let shared = dir.join("shared.txt");
        fs::write(&shared, "old\n").unwrap();
        let mut groups = [0 as libc::gid_t; 128];
        let n = unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) };
        let own = fs::metadata(&shared).unwrap().gid();
        let other = groups[..usize::try_from(n).unwrap_or(0)]
            .iter()
            .copied()
            .find(|&g| g != own && std::os::unix::fs::chown(&shared, None, Some(g)).is_ok());
        if let Some(gid) = other {
            fs::set_permissions(&shared, fs::Permissions::from_mode(0o664)).unwrap();
            save(&shared);
            let meta = fs::metadata(&shared).unwrap();
            assert_eq!(meta.gid(), gid);
            assert_eq!(meta.mode() & 0o7777, 0o664);
        }

        // Someone else may write the file, and it carries a note.
        let listed = dir.join("listed.txt");
        fs::write(&listed, "old\n").unwrap();
        let acl = acl_for(12_345);
        if set_xattr(&listed, ACL, &acl) {
            save(&listed);
            assert_eq!(xattr(&listed, ACL), acl);
        }
        if set_xattr(&listed, NOTE, b"keep me") {
            save(&listed);
            assert_eq!(xattr(&listed, NOTE), b"keep me");
        }

        // A private file in a folder that opens new files to someone stays private.
        let folder = dir.join("folder");
        fs::create_dir(&folder).unwrap();
        let private = folder.join("private.txt");
        fs::write(&private, "old\n").unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o640)).unwrap();
        if set_xattr(&folder, DEFAULT_ACL, &acl) {
            save(&private);
            assert_eq!(xattr(&private, ACL), b"");
            assert_eq!(fs::metadata(&private).unwrap().mode() & 0o777, 0o640);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf8_saves_reuse_the_text_buffer() {
        for encoding in [Encoding::Utf8, Encoding::Windows1252] {
            let text = "Größe →".repeat(8192);
            let ptr = text.as_ptr();
            let (bytes, written) = encoding.encode(text);
            assert_eq!(written, Encoding::Utf8);
            assert_eq!(bytes.as_ptr(), ptr);
        }
    }

    #[test]
    fn old_encodings_survive_opening_and_saving() {
        let dir = save_dir("encoding");
        let path = dir.join("alt.txt");
        // Every byte a text may have, in lines.
        let mut raw: Vec<u8> = b"M\xfcller, 5 \x80\r\n".to_vec();
        raw.extend(0x20..=0xffu8);
        raw.extend(b"\r\n");
        fs::write(&path, &raw).unwrap();
        let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
        assert_eq!(buf.lines[0], "Müller, 5 €");
        assert_eq!(buf.old_encoding(), Some("Windows-1252"));
        buf.save(None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), raw);

        // What is typed is stored the same way.
        buf.lines = vec!["Größe".into()];
        buf.save(None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"Gr\xf6\xdfe\r\n");
        fs::write(&path, "UTF-8\n").unwrap();
        buf.reload().unwrap();
        assert_eq!(buf.old_encoding(), None);
        assert!(buf.undo());
        buf.save(None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"Gr\xf6\xdfe\r\n");
        // Unless the encoding has no such character: nothing is lost then.
        buf.lines = vec!["Größe →".into()];
        assert!(buf.save(None).is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), "Größe →\r\n");
        assert_eq!(buf.old_encoding(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn special_files_never_stall_the_editor_or_get_replaced() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;
        let dir = save_dir("pipe");
        let fifo = dir.join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(read_file(&fifo).is_err());
        assert!(read_for_search(&fifo, 1024).unwrap().is_none());
        assert!(write_file(&fifo, b"hello").is_err());
        assert!(fs::metadata(&fifo).unwrap().file_type().is_fifo());
        let link = dir.join("link");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        assert!(write_file(&link, b"hello").is_err());
        assert!(link.is_symlink());
        assert_eq!(read_limited(&b"abc"[..], 3).unwrap(), b"abc");
        assert_eq!(
            read_limited(std::io::repeat(0), 3).unwrap_err().kind(),
            std::io::ErrorKind::FileTooLarge
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_cannot_be_opened_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = save_dir("unreadable");
        let picture = dir.join("bild.png");
        fs::write(&picture, b"\x89PNG\r\n\x1a\n\0\0").unwrap();
        let utf16 = dir.join("utf16.txt");
        fs::write(&utf16, b"\xff\xfeH\0i\0").unwrap();
        let no_bom = dir.join("utf16-no-bom.txt");
        fs::write(&no_bom, b"H\0i\0").unwrap();
        let secret = dir.join("secret.txt");
        fs::write(&secret, "x").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        for path in [&picture, &utf16, &no_bom, &secret, &dir] {
            // Root may read everything.
            if path == &secret && unsafe { libc::geteuid() } == 0 {
                continue;
            }
            let error = EditorBuffer::from_file(path.clone()).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tabs_and_wide_characters_take_their_cells() {
        let buf = buffer_with(true, &["\tab\tc", "日本x"]);
        // Tab stops every four cells: the second tab fills what "ab" leaves of its four.
        let cells: Vec<usize> = (0..=5).map(|c| buf.cell_of(0, c)).collect();
        assert_eq!(cells, [0, 4, 5, 6, 8, 9]);
        let cols: Vec<usize> = (0..=9).map(|c| buf.col_of_cell(0, c)).collect();
        assert_eq!(cols, [0, 0, 0, 0, 1, 2, 3, 3, 4, 5]);
        assert_eq!(buf.cell_of(1, 2), 4);
        assert_eq!(buf.col_of_cell(1, 3), 1);
        // A click on the right half of a tab goes behind it, in Vim on it.
        assert_eq!(buf.col_for_click(0, 1), 0);
        assert_eq!(buf.col_for_click(0, 2), 1);
        assert_eq!(buf.col_for_click(0, 4), 1);
        assert_eq!(buf.col_for_click(0, 99), 5);
        assert_eq!(
            buffer_with(false, &["\tab"]).col_for_click(0, 3),
            0,
            "on the tab"
        );

        // Straight down from a tab-indented line to one indented with spaces.
        let mut buf = buffer_with(true, &["\tab", "    cd"]);
        buf.col = 1;
        buf.move_down(1);
        assert_eq!(buf.col, 4);
        buf.move_up(1);
        assert_eq!(buf.col, 1);

        // A line of tabs scrolls by what it takes on the screen.
        let mut buf = buffer_with(true, &[&"\t".repeat(30)]);
        buf.move_line_end();
        buf.ensure_visible(10, 80);
        assert_eq!(buf.scroll_col, 120 + 1 - 80);
    }

    #[test]
    fn indentation_follows_the_file() {
        let mut buf = buffer_with(true, &["all:"]);
        buf.path = Some("/tmp/Makefile".into());
        buf.move_line_end();
        buf.insert_newline_autoindent();
        assert_eq!(buf.lines[1], "\t");
        buf.type_text("cc");
        buf.type_tab();
        assert_eq!(buf.lines[1], "\tcc\t");

        let mut buf = buffer_with(true, &["{", "\tone,", "}"]);
        buf.type_tab();
        assert_eq!(buf.lines[0], "\t{");

        let mut buf = buffer_with(true, &["if x:", "  y"]);
        buf.tab_width = 2;
        buf.type_tab();
        assert_eq!(buf.lines[0], "  if x:");
        buf.move_line_end();
        buf.insert_newline_autoindent();
        assert_eq!(buf.lines[1], "    ");
    }

    #[test]
    fn the_project_is_searched_to_the_last_folder() {
        let dir = save_dir("project");
        let deep = dir.join("a/src/main/java/de/firma/app");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("Deep.java"), "// Needle\n").unwrap();
        // More files than the search used to look at, sorted before the next hit.
        let many = dir.join("b");
        fs::create_dir_all(&many).unwrap();
        for i in 0..600 {
            fs::write(many.join(format!("{i}.txt")), "hay\n").unwrap();
        }
        fs::write(dir.join("z.txt"), b"needle f\xfcr alle\n").unwrap();
        // Larger than half a megabyte, and a picture.
        fs::write(
            dir.join("log.txt"),
            format!("{}needle", "x\n".repeat(400_000)),
        )
        .unwrap();
        fs::write(dir.join("p.png"), b"\x89PNG\0needle").unwrap();

        let limits = SearchLimits::default();
        let result = search_project(&dir, "needle", limits, &|| false);
        let found: Vec<&str> = result.hits.iter().map(|h| h.rel_path.as_str()).collect();
        assert_eq!(
            found,
            ["a/src/main/java/de/firma/app/Deep.java", "log.txt", "z.txt"]
        );
        assert!(!result.cut && !result.more_hits);
        assert_eq!(result.skipped, 0);

        // What is left out is told.
        let small = SearchLimits {
            file_bytes: 1000,
            ..limits
        };
        assert_eq!(search_project(&dir, "needle", small, &|| false).skipped, 1);
        let one = SearchLimits { hits: 1, ..limits };
        let result = search_project(&dir, "needle", one, &|| false);
        assert!(result.more_hits && result.hits.len() == 1);
        let short = SearchLimits {
            time: std::time::Duration::ZERO,
            ..limits
        };
        assert!(search_project(&dir, "needle", short, &|| false).cut);

        // A cut list has everything of the top level, and keeps the order of the tree.
        let tree = scan_project_files(&dir, 8, &|| false);
        assert!(tree.cut);
        let names: Vec<&str> = tree.entries.iter().map(|e| e.rel_name.as_str()).collect();
        assert_eq!(names[..2], ["a", "a/src"]);
        assert_eq!(names[names.len() - 3..], ["log.txt", "p.png", "z.txt"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn match_counts_follow_the_text_and_the_cursor() {
        let mut buf = buffer_with(true, &["foo foo", "bar", "a foo"]);
        buf.search_query = "foo".into();
        assert_eq!(buf.search_match_stats(), (1, 3));
        buf.move_down(1);
        assert_eq!(buf.search_match_stats(), (2, 3));
        // Every way to change the text counts anew.
        buf.type_text("foo");
        assert_eq!(buf.search_match_stats(), (3, 4));
        buf.backspace();
        assert_eq!(buf.search_match_stats().1, 3);
        buf.paste_text("o\nfoo\nfoo");
        assert_eq!(buf.lines, ["foo foo", "foo", "foo", "foobar", "a foo"]);
        assert_eq!(buf.search_match_stats().1, 6);
        assert!(buf.undo());
        assert_eq!(buf.search_match_stats().1, 3);
        assert!(buf.redo());
        assert_eq!(buf.search_match_stats().1, 6);
        buf.select_all();
        buf.delete_selection();
        assert_eq!(buf.search_match_stats(), (0, 0));
        buf.search_query = "FO".into();
        buf.type_text("xfoo");
        assert_eq!(buf.search_match_stats(), (1, 1));
    }

    #[test]
    fn many_lines_go_into_a_large_file_at_once() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = (0..300_000).map(|i| format!("line {i}")).collect();
        buf.set_cua(true);
        buf.col = 4;
        let text = "x\n".repeat(20_000);
        let started = std::time::Instant::now();
        buf.paste_text(&text);
        assert_eq!(buf.lines.len(), 320_000);
        assert_eq!(buf.lines[0], "linex");
        assert_eq!(buf.lines[20_000], " 0");
        assert_eq!((buf.row, buf.col), (20_000, 0));
        // Line by line this took several seconds.
        assert!(started.elapsed() < std::time::Duration::from_secs(2));

        // Vim's register, by line and within a line.
        let mut buf = buffer_with(false, &["one", "two"]);
        buf.register = "a\nb".into();
        buf.register_linewise = true;
        buf.paste_register(false);
        assert_eq!(buf.lines, ["one", "a", "b", "two"]);
        assert_eq!(buf.row, 1);
        buf.register_linewise = false;
        buf.row = 0;
        buf.paste_register(false);
        assert_eq!(buf.lines, ["oa", "bne", "a", "b", "two"]);
        assert_eq!((buf.row, buf.col), (1, 1));
    }

    #[test]
    fn git_marks_show_for_a_relative_path() {
        // The tests run in the folder of the crate; a relative path has to start there.
        let dir = PathBuf::from("../../target").join(format!("edit-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let file = dir.join("src/m.txt");
        fs::write(&file, "one\ntwo\n").unwrap();
        // No git in the build sandbox: nothing to test.
        if git(&["init", "-q"]) && git(&["add", "."]) && git(&["commit", "-q", "-m", "x"]) {
            fs::write(&file, "one\nTWO\n").unwrap();
            for path in [file.clone(), fs::canonicalize(&file).unwrap()] {
                let buf = EditorBuffer::from_file(path).unwrap();
                assert_eq!(buf.git_marks.get(&1), Some(&GitLineMark::Modified));
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Writes `content` the way most editors save: a new file, renamed over the old one.
    fn replace_by_rename(path: &Path, content: &str) {
        let tmp = path.with_extension("other-editor-tmp");
        fs::write(&tmp, content).unwrap();
        fs::rename(&tmp, path).unwrap();
    }

    fn set_mtime(path: &Path, time: std::time::SystemTime) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    #[test]
    fn notices_what_other_programs_do_to_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = save_dir("disk");
        let path = dir.join("notes.txt");
        fs::write(&path, "one\ntwo\n").unwrap();
        let opened = fs::metadata(&path).unwrap().modified().unwrap();
        let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
        assert_eq!(buf.disk_change(), None);

        // Permissions are not content.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(buf.disk_change(), None);

        // Written in place, other size.
        fs::write(&path, "one\ntwo\nthree\n").unwrap();
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));
        buf.reload().unwrap();
        assert_eq!(buf.lines, ["one", "two", "three"]);
        assert_eq!(buf.disk_change(), None);

        // Written in place, same size, later.
        fs::write(&path, "ONE\ntwo\nthree\n").unwrap();
        set_mtime(&path, opened + std::time::Duration::from_secs(90));
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));
        buf.reload().unwrap();

        // Replaced by a rename: same size and same time, but another file.
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        replace_by_rename(&path, "ONE\nTWO\nthree\n");
        set_mtime(&path, before);
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));
        buf.reload().unwrap();
        assert_eq!(buf.lines[1], "TWO");

        // Deleted, and created again.
        fs::remove_file(&path).unwrap();
        assert_eq!(buf.disk_change(), Some(DiskChange::Deleted));
        assert!(buf.reload().is_err());
        assert_eq!(buf.lines[1], "TWO", "a failed reload leaves the text alone");
        fs::write(&path, "new\n").unwrap();
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));

        // A file that appears where the buffer was opened without one.
        let fresh = dir.join("fresh.txt");
        let mut new_buf = EditorBuffer::from_file(fresh.clone()).unwrap();
        assert_eq!(new_buf.disk_change(), None);
        fs::write(&fresh, "someone else\n").unwrap();
        assert_eq!(new_buf.disk_change(), Some(DiskChange::Modified));
        new_buf.reload().unwrap();
        assert_eq!(new_buf.lines, ["someone else"]);

        assert_eq!(EditorBuffer::new_empty().disk_change(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn own_saves_are_not_changes_by_another_program() {
        let dir = save_dir("own-save");
        // Saved by rename, saved in place (hard link), saved through a symlink, saved
        // where there was no file, saved over a deleted file, saved under a new name.
        let plain = dir.join("plain.txt");
        fs::write(&plain, "a\n").unwrap();
        let linked = dir.join("linked.txt");
        fs::write(&linked, "a\n").unwrap();
        fs::hard_link(&linked, dir.join("second-name")).unwrap();
        let soft = dir.join("soft");
        std::os::unix::fs::symlink(&plain, &soft).unwrap();

        for path in [plain.clone(), linked, soft, dir.join("new.txt")] {
            let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
            buf.lines = vec!["changed".into(), "twice as long as before".into()];
            buf.save(None).unwrap();
            assert_eq!(buf.disk_change(), None, "{path:?}");
            buf.lines.push("again".into());
            buf.save(None).unwrap();
            assert_eq!(buf.disk_change(), None, "{path:?}");
        }

        let mut buf = EditorBuffer::from_file(plain.clone()).unwrap();
        fs::remove_file(&plain).unwrap();
        assert_eq!(buf.check_disk(), Some(DiskChange::Deleted));
        assert!(buf.has_unsaved_text(), "the text is only in the buffer now");
        buf.save(None).unwrap();
        assert_eq!(buf.disk_change(), None);
        assert_eq!(buf.disk_notice, None);
        assert!(!buf.has_unsaved_text());
        assert!(plain.exists());

        // Under a new name the buffer belongs to the new file.
        let other = dir.join("other.txt");
        buf.save(Some(other.clone())).unwrap();
        fs::write(&plain, "the old file moves on\n").unwrap();
        assert_eq!(buf.disk_change(), None);
        fs::write(&other, "the new one changes\n").unwrap();
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_under_the_name_of_another_file_is_a_conflict() {
        let dir = save_dir("exists");
        let (own, other) = (dir.join("own.txt"), dir.join("other.txt"));
        fs::write(&own, "mine\n").unwrap();
        fs::write(&other, "IMPORTANT\n").unwrap();

        // An untitled buffer, and one that has another file.
        let untitled = EditorBuffer::new_empty();
        assert_eq!(
            untitled.save_conflict(Some(&other)),
            Some(SaveConflict::Exists)
        );
        assert_eq!(untitled.save_conflict(Some(&dir.join("new.txt"))), None);
        assert_eq!(untitled.save_conflict(None), None);
        let buf = EditorBuffer::from_file(own.clone()).unwrap();
        assert_eq!(buf.save_conflict(Some(&other)), Some(SaveConflict::Exists));

        // The buffer's own file, however it is spelled, is no other file.
        assert_eq!(buf.save_conflict(None), None);
        assert_eq!(buf.save_conflict(Some(&own)), None);
        let soft = dir.join("soft");
        std::os::unix::fs::symlink(&own, &soft).unwrap();
        assert_eq!(buf.save_conflict(Some(&soft)), None);
        // Unless another program changed it.
        fs::write(&own, "changed by another program\n").unwrap();
        assert_eq!(buf.save_conflict(None), Some(SaveConflict::Changed));
        assert_eq!(buf.save_conflict(Some(&soft)), Some(SaveConflict::Exists));
        // Deleted: nothing to lose. A folder: saving says what is wrong.
        fs::remove_file(&own).unwrap();
        assert_eq!(buf.save_conflict(None), None);
        assert_eq!(buf.save_conflict(Some(&dir)), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_notice_is_raised_once_per_change() {
        let dir = save_dir("notice");
        let path = dir.join("a.txt");
        fs::write(&path, "a\n").unwrap();
        let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
        assert_eq!(buf.check_disk(), None);

        fs::write(&path, "changed by another program\n").unwrap();
        assert_eq!(buf.check_disk(), Some(DiskChange::Modified));
        assert_eq!(buf.disk_notice, Some(DiskChange::Modified));
        // Dismissed: no bar for this state of the file, but saving still has to ask.
        buf.dismiss_disk_notice();
        assert_eq!(buf.check_disk(), None);
        assert_eq!(buf.disk_notice, None);
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));
        // Changed again: the bar is back.
        fs::write(&path, "and once more, longer than before\n").unwrap();
        assert_eq!(buf.check_disk(), Some(DiskChange::Modified));

        // Deleted: also once, and the text counts as unsaved even when dismissed.
        fs::remove_file(&path).unwrap();
        assert_eq!(buf.check_disk(), Some(DiskChange::Deleted));
        buf.dismiss_disk_notice();
        assert_eq!(buf.check_disk(), None);
        assert!(buf.has_unsaved_text());
        // Back again (a tool that deletes and rewrites): to reload, not unsaved.
        fs::write(&path, "back\n").unwrap();
        assert_eq!(buf.check_disk(), Some(DiskChange::Modified));
        assert!(!buf.has_unsaved_text());
        buf.reload().unwrap();
        assert_eq!(buf.check_disk(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_takes_the_file_and_can_be_undone() {
        let dir = save_dir("reload");
        let path = dir.join("a.txt");
        fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
        buf.push_undo();
        buf.lines[0] = "my edit".into();
        buf.modified = true;
        buf.row = 2;
        buf.col = 4;

        // Another editor saves the file with Windows line endings and no final one.
        replace_by_rename(&path, "eins\r\nzwei");
        buf.reload().unwrap();
        assert_eq!(buf.lines, ["eins", "zwei"]);
        assert!(!buf.modified);
        assert_eq!((buf.row, buf.col), (1, 3), "cursor stays inside the text");
        assert_eq!(buf.disk_change(), None);
        // Saving keeps the style the file has now.
        buf.lines.push("drei".into());
        buf.save(None).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "eins\r\nzwei\r\ndrei");

        // One undo step back is the text from before the reload, as unsaved edits.
        let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
        buf.push_undo();
        buf.lines[0] = "my edit".into();
        buf.modified = true;
        fs::write(&path, "theirs\n").unwrap();
        buf.reload().unwrap();
        assert_eq!(buf.lines, ["theirs"]);
        assert!(buf.undo());
        assert_eq!(buf.lines, ["my edit", "zwei", "drei"]);
        assert_eq!(buf.file_content(), "my edit\r\nzwei\r\ndrei");
        assert!(buf.modified);
        assert!(buf.redo());
        assert_eq!(buf.lines, ["theirs"]);
        assert_eq!(buf.file_content(), "theirs\n");
        assert!(!buf.modified);

        // A file that is no text any more: the buffer keeps what it has.
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(buf.reload().is_err());
        assert_eq!(buf.lines, ["theirs"]);
        assert_eq!(buf.disk_change(), Some(DiskChange::Modified));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_stats_stay_linear_on_one_huge_line() {
        // A minified file: one line, a match every few bytes. Used to take minutes (the column
        // of every match was counted from the line start) and froze the UI on each frame.
        let mut buf = EditorBuffer::new_empty();
        buf.lines = vec!["aä;".repeat(400_000)];
        buf.search_query = "A".into();
        buf.col = 3 * 200_000;
        let started = std::time::Instant::now();
        assert_eq!(buf.search_match_stats(), (200_001, 400_000));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn bracket_matching_backwards_with_multibyte_text() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = vec!["fn ä() { // «".into(), "".into(), "  ö(é) }".into()];
        buf.row = 2;
        buf.col = 7; // '}'
        assert_eq!(buf.find_matching_bracket(), Some((0, 7)));
        buf.col = 5; // ')'
        assert_eq!(buf.find_matching_bracket(), Some((2, 3)));
        buf.col = 3; // '('
        assert_eq!(buf.find_matching_bracket(), Some((2, 5)));
        // The per-frame variant gives up instead of scanning a huge buffer.
        buf.lines = vec!["{".into(), "x".repeat(4096)];
        buf.row = 0;
        buf.col = 0;
        assert_eq!(buf.find_matching_bracket_within(1024), None);
    }

    #[test]
    fn undo_snapshots_share_unchanged_lines() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = (0..10_000)
            .map(|i| format!("line {i} with some text"))
            .collect();
        let original = buf.lines.clone();

        buf.push_undo();
        buf.lines[5_000].push_str(" edited");
        buf.push_undo();
        buf.lines.insert(10, "inserted".into());
        let final_lines = buf.lines.clone();

        // Second snapshot only allocated the one changed line; everything else is shared.
        let (a, b) = (&buf.undo_stack[0], &buf.undo_stack[1]);
        assert!(Arc::ptr_eq(&a.lines[0], &b.lines[0]));
        assert!(Arc::ptr_eq(&a.lines[9_999], &b.lines[9_999]));
        assert!(!Arc::ptr_eq(&a.lines[5_000], &b.lines[5_000]));
        assert!(
            b.cost < 10_000 * 24,
            "cost {} should be ~pointer array only",
            b.cost
        );

        assert!(buf.undo());
        assert_eq!(buf.lines[5_000], "line 5000 with some text edited");
        assert_eq!(buf.lines.len(), 10_000);
        assert!(buf.undo());
        assert_eq!(buf.lines, original);
        assert!(!buf.undo());
        assert!(buf.redo());
        assert!(buf.redo());
        assert_eq!(buf.lines, final_lines);
        assert!(!buf.redo());
    }

    fn buffer_with(cua: bool, lines: &[&str]) -> EditorBuffer {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = lines.iter().map(|l| l.to_string()).collect();
        buf.set_cua(cua);
        buf
    }

    #[test]
    fn erased_text_comes_back_in_standard_mode() {
        let mut buf = buffer_with(true, &["hello world"]);
        buf.move_line_end();
        for _ in 0..6 {
            buf.backspace();
        }
        assert_eq!(buf.lines, ["hello"]);
        assert!(buf.undo());
        assert_eq!(buf.lines, ["hello world"]);
        assert!(!buf.undo(), "one run of erasing is one step");

        // Typing and erasing right after each other are two steps.
        buf.move_line_end();
        buf.type_text("!");
        buf.type_text("?");
        buf.backspace();
        buf.backspace();
        buf.backspace();
        assert_eq!(buf.lines, ["hello worl"]);
        assert!(buf.undo());
        assert_eq!(buf.lines, ["hello world!?"]);
        assert!(buf.undo());
        assert_eq!(buf.lines, ["hello world"]);
    }

    fn select(buf: &mut EditorBuffer, anchor: (usize, usize), cursor: (usize, usize)) {
        buf.visual_anchor = Some(anchor);
        buf.mode = VimMode::Visual;
        (buf.row, buf.col) = cursor;
    }

    #[test]
    fn failed_cut_keeps_the_selection_and_the_previous_register() {
        let mut buf = buffer_with(true, &["aß", "cd"]);
        buf.register = "previous".into();
        select(&mut buf, (0, 1), (1, 1));
        let before = buf.selection();
        assert!(!buf.transfer_selection(true, true, |_| false));
        assert_eq!(buf.selection(), before);
        assert_eq!(buf.register, "previous");
        assert_eq!(buf.lines, ["aß", "cd"]);
        assert!(buf.transfer_selection(true, true, |text| text == "ß\nc"));
        assert_eq!(buf.lines, ["ad"]);
        assert_eq!(buf.register, "ß\nc");
        assert!(buf.undo());
        assert_eq!(buf.lines, ["aß", "cd"]);
        assert!(!buf.undo());

        let mut vim = buffer_with(false, &["abc"]);
        select(&mut vim, (0, 0), (0, 1));
        assert!(!vim.transfer_selection(true, false, |_| false));
        assert_eq!(vim.lines, ["c"]);
        assert_eq!(vim.register, "ab");
    }

    #[test]
    fn standard_mode_selects_up_to_the_cursor() {
        // One step to the right selects one character, in Vim the one under the cursor too.
        for (cua, left) in [(true, "bcdef"), (false, "cdef")] {
            let mut buf = buffer_with(cua, &["abcdef"]);
            select(&mut buf, (0, 0), (0, 1));
            buf.yank_or_delete_visual(true);
            assert_eq!(buf.lines, [left]);
        }
        // Replacing the end of a line stays at the end, in one undo step.
        let mut buf = buffer_with(true, &["abcdef"]);
        select(&mut buf, (0, 3), (0, 6));
        buf.type_text("X");
        buf.type_text("Y");
        assert_eq!(buf.lines, ["abcXY"]);
        assert_eq!(buf.mode, VimMode::Insert);
        assert!(buf.undo());
        assert_eq!(buf.lines, ["abcdef"]);

        // Back to where the selection began: nothing is selected, nothing goes.
        select(&mut buf, (0, 2), (0, 2));
        assert_eq!(buf.selection(), None);
        buf.type_text("-");
        assert_eq!(buf.lines, ["ab-cdef"]);

        // Over several lines, from right to left.
        let mut buf = buffer_with(true, &["one", "two", "three"]);
        select(&mut buf, (2, 0), (0, 3));
        buf.yank_or_delete_visual(false);
        assert_eq!(buf.register, "\ntwo\n");
        select(&mut buf, (2, 0), (0, 3));
        buf.paste_text(", ");
        assert_eq!(buf.lines, ["one, three"]);
        assert_eq!((buf.row, buf.col), (0, 5));
    }

    #[test]
    fn mouse_and_select_all_take_the_whole_text_in_standard_mode() {
        let mut buf = buffer_with(true, &["first", "say hello"]);
        buf.select_word(1, 5);
        buf.type_text("hi");
        assert_eq!(buf.lines, ["first", "say hi"]);
        // The last line: its text goes, what is typed does not land in the line above.
        buf.select_line(1);
        buf.type_text("X");
        assert_eq!(buf.lines, ["first", "X"]);
        buf.select_all();
        assert!(buf.delete_selection());
        assert_eq!(buf.lines, [""]);

        let mut buf = buffer_with(false, &["first", "say hello"]);
        buf.select_word(1, 5);
        buf.yank_or_delete_visual(false);
        assert_eq!(buf.register, "hello");
        buf.select_line(1);
        buf.yank_or_delete_visual(true);
        assert_eq!(buf.lines, ["first"]);
        assert!(buf.register_linewise);
    }

    #[test]
    fn a_selection_ends_where_vim_starts_to_write() {
        type Command = fn(&mut EditorBuffer);
        let commands: [Command; 3] = [
            |b| b.enter_insert(),
            |b| b.open_line_below(),
            |b| b.open_line_above(),
        ];
        for command in commands {
            let mut buf = buffer_with(false, &["foo bar baz"]);
            buf.select_word(0, 4);
            command(&mut buf);
            assert_eq!(buf.selection(), None);
            assert_eq!(buf.mode, VimMode::Insert);
            buf.type_text("!");
            assert_eq!(buf.lines.concat().len(), "foo bar baz!".len());
        }

        // Joining lines while selecting left an anchor in a line that is gone: the
        // editor died at the next `d`.
        let mut buf = buffer_with(false, &["one", "two"]);
        select(&mut buf, (1, 1), (0, 0));
        buf.join_lines();
        buf.yank_or_delete_visual(true);
        assert_eq!(buf.lines, ["one two"]);
        // Undo leaves VISUAL mode along with the selection.
        select(&mut buf, (0, 1), (0, 3));
        assert!(buf.undo());
        assert_eq!(buf.mode, VimMode::Normal);
    }

    #[test]
    fn page_document_and_word_keys_work_while_writing() {
        for cua in [true, false] {
            let mut buf = buffer_with(cua, &["one two", "", "three", "last a"]);
            buf.enter_insert();
            buf.navigate(Nav::PageDown, false, 2);
            assert_eq!(buf.row, 2);
            buf.navigate(Nav::PageUp, false, 20);
            assert_eq!(buf.row, 0);
            buf.navigate(Nav::DocEnd, false, 2);
            assert_eq!((buf.row, buf.col), (3, 6));
            // From behind a word of one letter to its start, not past it.
            buf.navigate(Nav::WordPrev, false, 2);
            assert_eq!(buf.col, 5);
            // Behind the last word, so that typing goes on there.
            buf.navigate(Nav::WordNext, false, 2);
            buf.type_text("b");
            assert_eq!(buf.lines[3], "last ab");
            buf.navigate(Nav::DocStart, false, 2);
            assert_eq!((buf.row, buf.col), (0, 0));
        }
    }

    #[test]
    fn moving_on_without_shift_ends_a_selection_in_standard_mode() {
        let mut buf = buffer_with(true, &["one two"]);
        buf.navigate(Nav::WordNext, true, 2);
        assert_eq!(buf.selection(), Some(((0, 0), (0, 4))));
        buf.navigate(Nav::WordNext, false, 2);
        assert_eq!(buf.selection(), None);
        assert_eq!(buf.mode, VimMode::Insert);
        buf.type_text("!");
        assert_eq!(buf.lines, ["one two!"]);

        let mut buf = buffer_with(true, &["one", "two", "three"]);
        buf.navigate(Nav::DocEnd, true, 2);
        assert!(buf.delete_selection());
        assert_eq!(buf.lines, [""]);

        // Vim: motions extend a visual selection, writing ends it.
        let mut buf = buffer_with(false, &["one two three"]);
        select(&mut buf, (0, 0), (0, 0));
        buf.navigate(Nav::WordNext, false, 2);
        assert_eq!(buf.selection(), Some(((0, 0), (0, 5))));
    }

    #[test]
    fn an_edit_after_undo_cannot_be_overwritten_by_redo() {
        for cua in [true, false] {
            let mut buf = buffer_with(cua, &["abc"]);
            buf.mode = VimMode::Insert;
            buf.move_line_end();
            buf.push_undo();
            buf.type_text("X");
            assert!(buf.undo());
            buf.mode = VimMode::Insert;
            buf.move_line_end();
            buf.backspace();
            buf.backspace();
            assert_eq!(buf.lines, ["a"]);
            assert!(!buf.redo(), "cua: {cua}");
            assert_eq!(buf.lines, ["a"]);
            assert!(buf.undo());
            assert_eq!(buf.lines, ["abc"]);
        }
    }

    #[test]
    fn typing_on_after_saving_counts_as_unsaved_whatever_is_undone() {
        let dir = save_dir("saved-state");
        for cua in [true, false] {
            let path = dir.join(format!("cua-{cua}.txt"));
            fs::write(&path, "abc\n").unwrap();
            let mut buf = EditorBuffer::from_file(path.clone()).unwrap();
            buf.set_cua(cua);
            // Vim: `A`, type, Ctrl+S, type on without leaving INSERT mode.
            buf.push_undo();
            buf.mode = VimMode::Insert;
            buf.move_line_end();
            buf.type_text("1");
            buf.save(None).unwrap();
            assert!(!buf.modified);
            buf.type_text("2");
            assert!(buf.modified);
            // Back to what the file holds, and forward again.
            assert!(buf.undo());
            assert_eq!(buf.lines, ["abc1"]);
            assert!(!buf.modified);
            assert!(buf.redo());
            assert_eq!(buf.lines, ["abc12"]);
            assert!(buf.modified, "cua: {cua}");
            assert_eq!(fs::read_to_string(&path).unwrap(), "abc1\n");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vim_editing_motions_undo_and_syntax() {
        let mut buf = EditorBuffer::new_empty();
        buf.lines = vec!["fn main() {".into(), "    let x = 42;".into(), "}".into()];
        buf.lang = Language::Rust;

        // Word motion + dd + p + undo
        buf.move_word_next();
        assert_eq!(buf.col, 3); // "main"
        buf.row = 1;
        buf.delete_current_line();
        assert_eq!(buf.lines.len(), 2);
        buf.paste_register(false);
        assert_eq!(buf.lines.len(), 3);
        assert!(buf.undo());
        assert_eq!(buf.lines.len(), 2);
        assert!(buf.redo());
        assert_eq!(buf.lines.len(), 3);

        // Search
        buf.search_query = "42".into();
        buf.row = 0;
        assert!(buf.search_next(true));
        assert!(buf.lines[buf.row].contains("42"));

        // Syntax highlighting
        let toks = tokenize_line("fn main() { // hi", Language::Rust);
        assert_eq!(toks[0], crate::syntax::TokenKind::Keyword);
        assert_eq!(toks[toks.len() - 1], crate::syntax::TokenKind::Comment);

        // Bracket matching + smart auto-indent
        buf.lines = vec!["fn main() {".into(), "    let x = 42;".into(), "}".into()];
        buf.row = 0;
        buf.col = 10; // '{'
        assert_eq!(buf.find_matching_bracket(), Some((2, 0)));
        assert!(buf.jump_matching_bracket());
        assert_eq!((buf.row, buf.col), (2, 0));

        buf.mode = VimMode::Insert;
        buf.row = 0;
        buf.col = 11; // right after '{'
        buf.insert_newline_autoindent();
        assert_eq!(buf.row, 1);
        assert_eq!(buf.lines[1], "    ");

        // Git diff hunk parsing
        let diff =
            "@@ -1,0 +2,2 @@\n+added1\n+added2\n@@ -5,1 +7,1 @@\n-old\n+mod\n@@ -10,2 +11,0 @@\n";
        let marks = parse_git_diff_hunks(diff);
        assert_eq!(marks.get(&1), Some(&GitLineMark::Added));
        assert_eq!(marks.get(&2), Some(&GitLineMark::Added));
        assert_eq!(marks.get(&6), Some(&GitLineMark::Modified));
        assert_eq!(marks.get(&10), Some(&GitLineMark::Deleted));
    }
}
