//! MIME types and application associations (freedesktop shared-mime-info, desktop
//! entries and `mimeapps.list`), plus launching a desktop entry with file arguments.
//!
//! Everything is loaded lazily once per process from the XDG data / config dirs; the
//! user's `mimeapps.list` is re-read on every lookup so "remember as default" takes
//! effect immediately.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const DIRECTORY: &str = "inode/directory";
pub const TEXT_PLAIN: &str = "text/plain";
pub const OCTET_STREAM: &str = "application/octet-stream";

fn data_home() -> PathBuf {
    env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::fs_ops::home_dir().join(".local/share"))
}

fn config_home() -> PathBuf {
    env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::fs_ops::home_dir().join(".config"))
}

/// `$XDG_DATA_HOME` followed by `$XDG_DATA_DIRS` (most important first).
pub fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![data_home()];
    let sys = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for d in sys.split(':').filter(|d| !d.is_empty()) {
        let p = PathBuf::from(d);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    // NixOS keeps the system profile here even when XDG_DATA_DIRS is trimmed.
    for extra in ["/run/current-system/sw/share", "/usr/share"] {
        let p = PathBuf::from(extra);
        if p.is_dir() && !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

// ---------------------------------------------------------------------------
// shared-mime-info
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Glob {
    weight: u32,
    mime: String,
    pattern: String,
    case_sensitive: bool,
}

#[derive(Debug, Default)]
pub struct MimeDb {
    /// Lowercased `*.ext` suffix globs (the common case), keyed by extension.
    ext: HashMap<String, Vec<(u32, String)>>,
    /// Literal file names (`Makefile`, `README`) and everything else.
    other: Vec<Glob>,
    parents: HashMap<String, Vec<String>>,
    aliases: HashMap<String, String>,
    mime_dirs: Vec<PathBuf>,
}

impl MimeDb {
    pub fn global() -> &'static MimeDb {
        static DB: OnceLock<MimeDb> = OnceLock::new();
        DB.get_or_init(|| {
            let dirs: Vec<PathBuf> = data_dirs()
                .into_iter()
                .map(|d| d.join("mime"))
                .filter(|d| d.join("globs2").is_file())
                .collect();
            MimeDb::load(&dirs)
        })
    }

    /// Loads from `mime` directories, most important first.
    pub fn load(mime_dirs: &[PathBuf]) -> Self {
        let mut db = MimeDb {
            mime_dirs: mime_dirs.to_vec(),
            ..Default::default()
        };
        // Lower-priority dirs first so higher ones can override.
        for dir in mime_dirs.iter().rev() {
            if let Ok(s) = fs::read_to_string(dir.join("globs2")) {
                db.add_globs2(&s);
            }
            if let Ok(s) = fs::read_to_string(dir.join("subclasses")) {
                for line in s.lines() {
                    if let Some((child, parent)) = line.split_once(' ') {
                        let list = db.parents.entry(child.to_string()).or_default();
                        if !list.iter().any(|p| p == parent) {
                            list.push(parent.to_string());
                        }
                    }
                }
            }
            if let Ok(s) = fs::read_to_string(dir.join("aliases")) {
                for line in s.lines() {
                    if let Some((alias, canon)) = line.split_once(' ') {
                        db.aliases.insert(alias.to_string(), canon.to_string());
                    }
                }
            }
        }
        db
    }

    pub fn add_globs2(&mut self, content: &str) {
        for line in content.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let mut parts = line.splitn(4, ':');
            let (Some(w), Some(mime), Some(pattern)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let flags = parts.next().unwrap_or("");
            let weight = w.parse().unwrap_or(50);
            let case_sensitive = flags.split(',').any(|f| f == "cs");
            if let Some(ext) = pattern.strip_prefix("*.") {
                if !case_sensitive && !ext.contains(['*', '?', '[']) {
                    self.ext
                        .entry(ext.to_ascii_lowercase())
                        .or_default()
                        .push((weight, mime.to_string()));
                    continue;
                }
            }
            self.other.push(Glob {
                weight,
                mime: mime.to_string(),
                pattern: pattern.to_string(),
                case_sensitive,
            });
        }
    }

    pub fn unalias<'a>(&'a self, mime: &'a str) -> &'a str {
        self.aliases.get(mime).map(String::as_str).unwrap_or(mime)
    }

    /// MIME type from the file name alone (no content sniffing).
    pub fn type_for_name(&self, name: &str) -> Option<String> {
        let lower = name.to_ascii_lowercase();
        let mut best: Option<(u32, usize, &str)> = None;
        for g in &self.other {
            let matched = if g.case_sensitive {
                glob_match(&g.pattern, name)
            } else {
                glob_match(&g.pattern.to_ascii_lowercase(), &lower)
            };
            if matched && better(best, g.weight, g.pattern.len()) {
                best = Some((g.weight, g.pattern.len(), g.mime.as_str()));
            }
        }
        // Try every suffix ("archive.tar.gz" -> "tar.gz", then "gz"), longest wins on ties.
        let mut rest = lower.as_str();
        while let Some(dot) = rest.find('.') {
            rest = &rest[dot + 1..];
            if let Some(list) = self.ext.get(rest) {
                for (w, mime) in list {
                    if better(best, *w, rest.len() + 2) {
                        best = Some((*w, rest.len() + 2, mime.as_str()));
                    }
                }
            }
        }
        best.map(|(_, _, m)| m.to_string())
    }

    /// Detects the type of `path`: directories, name globs, then a cheap content check
    /// (text vs. binary) for names without a match.
    pub fn type_for_path(&self, path: &Path) -> String {
        if path.is_dir() {
            return DIRECTORY.into();
        }
        // FIFOs, sockets and devices by kind, as shared-mime-info does: their name
        // says nothing, and opening a FIFO to sniff it blocks until a writer appears.
        if let Some(special) = fs::metadata(path).ok().and_then(|m| special_type(&m)) {
            return special.into();
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(m) = self.type_for_name(&name) {
            return m;
        }
        sniff_content(path).to_string()
    }

    /// The type itself followed by all its ancestors (breadth first), ending with
    /// `text/plain` / `application/octet-stream` where that applies.
    pub fn with_parents(&self, mime: &str) -> Vec<String> {
        let mut out = vec![self.unalias(mime).to_string()];
        let mut i = 0;
        while i < out.len() {
            if let Some(ps) = self.parents.get(&out[i]) {
                for p in ps {
                    let p = self.unalias(p).to_string();
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
            i += 1;
        }
        if out[0].starts_with("text/") && !out.iter().any(|m| m == TEXT_PLAIN) {
            out.push(TEXT_PLAIN.into());
        }
        if out[0] != DIRECTORY && !out.iter().any(|m| m == OCTET_STREAM) {
            out.push(OCTET_STREAM.into());
        }
        out
    }

    /// Human readable description from `<mime>/<type>.xml` (localized when available).
    pub fn describe(&self, mime: &str) -> Option<String> {
        let lang = vexel_i18n::current_locale();
        for dir in &self.mime_dirs {
            let Ok(xml) = fs::read_to_string(dir.join(format!("{mime}.xml"))) else {
                continue;
            };
            return comment_from_xml(&xml, &lang);
        }
        None
    }
}

fn better(best: Option<(u32, usize, &str)>, weight: u32, len: usize) -> bool {
    match best {
        None => true,
        Some((bw, bl, _)) => weight > bw || (weight == bw && len > bl),
    }
}

fn comment_from_xml(xml: &str, lang: &str) -> Option<String> {
    let mut fallback = None;
    let mut rest = xml;
    while let Some(start) = rest.find("<comment") {
        rest = &rest[start + 8..];
        let Some(close) = rest.find('>') else { break };
        let attrs = &rest[..close];
        let body_start = close + 1;
        let Some(end) = rest[body_start..].find("</comment>") else {
            break;
        };
        let body = xml_unescape(&rest[body_start..body_start + end]);
        if attrs.contains(&format!("xml:lang=\"{lang}\"")) {
            return Some(body);
        }
        if !attrs.contains("xml:lang") && fallback.is_none() {
            fallback = Some(body);
        }
        rest = &rest[body_start + end..];
    }
    fallback
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// `inode/*` type for anything that is not a regular file or directory.
pub fn special_type(meta: &fs::Metadata) -> Option<&'static str> {
    use std::os::unix::fs::FileTypeExt;
    let t = meta.file_type();
    if t.is_fifo() {
        Some("inode/fifo")
    } else if t.is_socket() {
        Some("inode/socket")
    } else if t.is_char_device() {
        Some("inode/chardevice")
    } else if t.is_block_device() {
        Some("inode/blockdevice")
    } else {
        None
    }
}

/// `text/plain` for empty files or UTF-8 text without NUL bytes, otherwise octet-stream.
fn sniff_content(path: &Path) -> &'static str {
    let Ok(mut f) = fs::File::open(path) else {
        return OCTET_STREAM;
    };
    let mut buf = [0u8; 1024];
    let n = f.read(&mut buf).unwrap_or(0);
    let head = &buf[..n];
    if head.contains(&0) {
        return OCTET_STREAM;
    }
    match std::str::from_utf8(head) {
        Ok(_) => TEXT_PLAIN,
        // A multi-byte char may be cut at the buffer end.
        Err(e) if e.valid_up_to() + 4 > n => TEXT_PLAIN,
        Err(_) => OCTET_STREAM,
    }
}

/// Minimal fnmatch: `*`, `?` and `[...]` character classes.
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    fn rec(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|i| rec(&p[1..], &n[i..])),
            Some('?') => !n.is_empty() && rec(&p[1..], &n[1..]),
            Some('[') => {
                let Some(end) = p.iter().position(|&c| c == ']') else {
                    return !n.is_empty() && n[0] == '[' && rec(&p[1..], &n[1..]);
                };
                let Some(&c) = n.first() else { return false };
                let class = &p[1..end];
                let (negate, class) = match class.first() {
                    Some('!') | Some('^') => (true, &class[1..]),
                    _ => (false, class),
                };
                let mut hit = false;
                let mut i = 0;
                while i < class.len() {
                    if i + 2 < class.len() && class[i + 1] == '-' {
                        if class[i] <= c && c <= class[i + 2] {
                            hit = true;
                        }
                        i += 3;
                    } else {
                        if class[i] == c {
                            hit = true;
                        }
                        i += 1;
                    }
                }
                hit != negate && rec(&p[end + 1..], &n[1..])
            }
            Some(&c) => n.first() == Some(&c) && rec(&p[1..], &n[1..]),
        }
    }
    rec(&p, &n)
}

// ---------------------------------------------------------------------------
// Desktop entries
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopApp {
    /// Desktop file ID (`org.gnome.Evince.desktop`, `kde4-foo.desktop` for subdirs).
    pub id: String,
    pub name: String,
    pub exec: String,
    pub mime_types: Vec<String>,
    pub terminal: bool,
    pub no_display: bool,
    pub path: PathBuf,
}

/// Parses the `[Desktop Entry]` group. Returns `None` for hidden / non-application entries.
pub fn parse_desktop_entry(id: &str, path: &Path, content: &str, lang: &str) -> Option<DesktopApp> {
    let mut in_main = false;
    let mut name = None;
    let mut name_loc = None;
    let mut exec = None;
    let mut mime_types = Vec::new();
    let mut terminal = false;
    let mut no_display = false;
    let mut ty = None;
    let mut try_exec = None;
    let lang_short = lang.split(['_', '.', '@']).next().unwrap_or(lang);
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "Type" => ty = Some(v.to_string()),
            "Name" => name = Some(v.to_string()),
            "Exec" => exec = Some(v.to_string()),
            "TryExec" => try_exec = Some(v.to_string()),
            "MimeType" => {
                mime_types = v
                    .split(';')
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            "Terminal" => terminal = v == "true",
            "NoDisplay" => no_display = v == "true",
            "Hidden" if v == "true" => return None,
            _ => {
                if let Some(l) = k.strip_prefix("Name[").and_then(|r| r.strip_suffix(']')) {
                    if l == lang || (name_loc.is_none() && l == lang_short) {
                        name_loc = Some(v.to_string());
                    }
                }
            }
        }
    }
    if ty.as_deref() != Some("Application") {
        return None;
    }
    if let Some(te) = try_exec {
        find_program(&te)?;
    }
    Some(DesktopApp {
        id: id.to_string(),
        name: name_loc.or(name)?,
        exec: exec?,
        mime_types,
        terminal,
        no_display,
        path: path.to_path_buf(),
    })
}

pub fn find_program(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') {
        let p = PathBuf::from(prog);
        return p.is_file().then_some(p);
    }
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .map(|d| d.join(prog))
            .find(|p| p.is_file())
    })
}

fn scan_apps_dir(base: &Path, dir: &Path, lang: &str, out: &mut HashMap<String, DesktopApp>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let path = e.path();
        if path.is_dir() {
            scan_apps_dir(base, &path, lang, out);
            continue;
        }
        if path.extension().and_then(|x| x.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(rel) = path.strip_prefix(base) else {
            continue;
        };
        let id = rel.to_string_lossy().replace('/', "-");
        if out.contains_key(&id) {
            continue; // Earlier (higher priority) dir wins, even when it hides the app.
        }
        let parsed = vexel_protocol::sys::files::read_desktop_entry(&path)
            .ok()
            .and_then(|c| parse_desktop_entry(&id, &path, &c, lang));
        match parsed {
            Some(app) => {
                out.insert(id, app);
            }
            None => {
                // Remember hidden overrides so lower dirs cannot resurrect them.
                out.insert(
                    id.clone(),
                    DesktopApp {
                        id,
                        name: String::new(),
                        exec: String::new(),
                        mime_types: Vec::new(),
                        terminal: false,
                        no_display: true,
                        path,
                    },
                );
            }
        }
    }
}

/// All installed applications keyed by desktop file ID.
pub fn all_apps() -> &'static HashMap<String, DesktopApp> {
    static APPS: OnceLock<HashMap<String, DesktopApp>> = OnceLock::new();
    APPS.get_or_init(|| {
        let lang = vexel_i18n::current_locale();
        let mut out = HashMap::new();
        for d in data_dirs() {
            let base = d.join("applications");
            scan_apps_dir(&base, &base, &lang, &mut out);
        }
        out.retain(|_, a| !a.exec.is_empty());
        out
    })
}

// ---------------------------------------------------------------------------
// mimeapps.list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct Associations {
    pub defaults: HashMap<String, Vec<String>>,
    pub added: HashMap<String, Vec<String>>,
    pub removed: HashMap<String, HashSet<String>>,
}

impl Associations {
    /// Parses one `mimeapps.list`; entries already present (from a more important file) win.
    pub fn merge_file(&mut self, content: &str) {
        let mut group = "";
        for line in content.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                group = match line {
                    "[Default Applications]" => "d",
                    "[Added Associations]" => "a",
                    "[Removed Associations]" => "r",
                    _ => "",
                };
                continue;
            }
            let Some((mime, apps)) = line.split_once('=') else {
                continue;
            };
            let ids: Vec<String> = apps
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let mime = mime.trim().to_string();
            match group {
                "d" => {
                    self.defaults.entry(mime).or_insert(ids);
                }
                "a" => {
                    let list = self.added.entry(mime).or_default();
                    for id in ids {
                        if !list.contains(&id) {
                            list.push(id);
                        }
                    }
                }
                "r" => self.removed.entry(mime).or_default().extend(ids),
                _ => {}
            }
        }
    }

    pub fn load() -> Self {
        let mut a = Associations::default();
        let desktops: Vec<String> = env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let mut files = Vec::new();
        let mut push_dir = |dir: PathBuf| {
            for d in &desktops {
                files.push(dir.join(format!("{d}-mimeapps.list")));
            }
            files.push(dir.join("mimeapps.list"));
        };
        push_dir(config_home());
        let cfg_dirs = env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into());
        for d in cfg_dirs.split(':').filter(|d| !d.is_empty()) {
            push_dir(PathBuf::from(d));
        }
        for d in data_dirs() {
            push_dir(d.join("applications"));
        }
        for f in files {
            if let Ok(s) = fs::read_to_string(&f) {
                a.merge_file(&s);
            }
        }
        a
    }
}

/// Default application for `mime` (following parent types), if one is installed.
pub fn default_app(mime: &str) -> Option<&'static DesktopApp> {
    let db = MimeDb::global();
    let assoc = Associations::load();
    let apps = all_apps();
    let chain = db.with_parents(mime);
    for m in &chain {
        if let Some(ids) = assoc.defaults.get(m) {
            if let Some(app) = ids.iter().find_map(|id| apps.get(id)) {
                return Some(app);
            }
        }
        if m == OCTET_STREAM {
            break;
        }
    }
    apps_for(mime, &assoc).into_iter().next()
}

/// Applications that declare (or were associated with) `mime` or one of its parents,
/// most specific first. `application/octet-stream` handlers are left out.
pub fn apps_for(mime: &str, assoc: &Associations) -> Vec<&'static DesktopApp> {
    let db = MimeDb::global();
    let apps = all_apps();
    let mut out: Vec<&DesktopApp> = Vec::new();
    for m in db.with_parents(mime) {
        if m == OCTET_STREAM {
            break;
        }
        let removed = assoc.removed.get(&m);
        let mut level: Vec<&DesktopApp> = Vec::new();
        for id in assoc.added.get(&m).into_iter().flatten() {
            if let Some(app) = apps.get(id) {
                level.push(app);
            }
        }
        let mut declared: Vec<&DesktopApp> = apps
            .values()
            .filter(|a| a.mime_types.iter().any(|t| db.unalias(t) == m))
            .collect();
        // VEXEL's own apps first, then by name.
        declared.sort_by_key(|a| (!a.id.starts_with("vexel-"), a.name.to_lowercase()));
        level.extend(declared);
        for app in level {
            if removed.is_some_and(|r| r.contains(&app.id)) {
                continue;
            }
            if !out.iter().any(|a| a.id == app.id) {
                out.push(app);
            }
        }
    }
    out
}

/// Every visible application, sorted by name (for "show all applications").
pub fn visible_apps() -> Vec<&'static DesktopApp> {
    let mut v: Vec<&DesktopApp> = all_apps().values().filter(|a| !a.no_display).collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// Writes `mime=id` into `[Default Applications]` of the user's `mimeapps.list`,
/// keeping everything else in the file.
pub fn set_default(mime: &str, id: &str) -> std::io::Result<()> {
    let path = config_home().join("mimeapps.list");
    let content = fs::read_to_string(&path).unwrap_or_default();
    let updated = with_default(&content, mime, id);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("list.tmp");
    fs::write(&tmp, updated)?;
    fs::rename(tmp, path)
}

pub fn with_default(content: &str, mime: &str, id: &str) -> String {
    let mut out = Vec::new();
    let mut in_defaults = false;
    let mut done = false;
    let mut saw_group = false;
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if in_defaults && !done {
                out.push(format!("{mime}={id};"));
                done = true;
            }
            in_defaults = t == "[Default Applications]";
            saw_group |= in_defaults;
            out.push(line.to_string());
            continue;
        }
        if in_defaults && t.split_once('=').is_some_and(|(k, _)| k.trim() == mime) {
            if !done {
                out.push(format!("{mime}={id};"));
                done = true;
            }
            continue;
        }
        out.push(line.to_string());
    }
    if in_defaults && !done {
        out.push(format!("{mime}={id};"));
        done = true;
    }
    if !done {
        if !saw_group {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push("[Default Applications]".into());
        }
        out.push(format!("{mime}={id};"));
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

// ---------------------------------------------------------------------------
// Launching
// ---------------------------------------------------------------------------

/// Splits an `Exec` value into arguments (desktop entry quoting rules).
pub fn split_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut has_token = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quote = !in_quote;
                has_token = true;
            }
            '\\' if in_quote => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !in_quote => {
                if has_token {
                    args.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(cur);
    }
    args
}

/// `file://` URI escaped exactly like GLib's `g_filename_to_uri`: the shared thumbnail
/// cache (MD5 of the URI) and recently-used.xbel entries must match other apps'.
pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~!$&'()*+,:=@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// Expands the field codes of `exec` for `files`. Returns one argv per process to start
/// (`%f` / `%u` start one process per file).
pub fn expand_exec(app: &DesktopApp, files: &[PathBuf]) -> Vec<Vec<String>> {
    let tokens = split_exec(&app.exec);
    let single = tokens.iter().any(|t| t.contains("%f") || t.contains("%u"));
    let has_any = tokens
        .iter()
        .any(|t| ["%f", "%F", "%u", "%U"].iter().any(|code| t.contains(code)));
    let groups: Vec<Vec<PathBuf>> = if single {
        files.iter().map(|f| vec![f.clone()]).collect()
    } else {
        vec![files.to_vec()]
    };
    groups
        .into_iter()
        .map(|group| {
            let mut argv = Vec::new();
            for t in &tokens {
                match t.as_str() {
                    "%F" => argv.extend(group.iter().map(|f| f.to_string_lossy().into_owned())),
                    "%U" => argv.extend(group.iter().map(|f| file_uri(f))),
                    "%f" => argv.extend(group.first().map(|f| f.to_string_lossy().into_owned())),
                    "%u" => argv.extend(group.first().map(|f| file_uri(f))),
                    "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
                    _ => {
                        let mut out = String::new();
                        let mut it = t.chars().peekable();
                        while let Some(c) = it.next() {
                            if c == '%' {
                                match it.next() {
                                    Some('%') => out.push('%'),
                                    Some('c') => out.push_str(&app.name),
                                    Some('k') => out.push_str(&app.path.to_string_lossy()),
                                    Some('f') | Some('F') => {
                                        if let Some(f) = group.first() {
                                            out.push_str(&f.to_string_lossy());
                                        }
                                    }
                                    Some('u') | Some('U') => {
                                        if let Some(f) = group.first() {
                                            out.push_str(&file_uri(f));
                                        }
                                    }
                                    _ => {}
                                }
                            } else {
                                out.push(c);
                            }
                        }
                        argv.push(out);
                    }
                }
            }
            if !has_any {
                // Apps without a field code still get the files appended (like GLib does).
                argv.extend(group.iter().map(|f| f.to_string_lossy().into_owned()));
            }
            argv
        })
        .filter(|a| !a.is_empty())
        .collect()
}

/// Starts `app` with `files`; terminal apps run inside vexel-term.
pub fn launch(app: &DesktopApp, files: &[PathBuf]) -> Result<(), String> {
    let mut started = false;
    let mut last_err = None;
    for argv in expand_exec(app, files) {
        let mut cmd = if app.terminal {
            let mut c = Command::new(crate::fs_ops::sibling_binary("vexel-term"));
            c.arg("--");
            c.args(&argv);
            c
        } else {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        };
        if let Some(dir) = files.first().and_then(|f| f.parent()) {
            cmd.current_dir(dir);
        }
        cmd.stderr(Stdio::null());
        match crate::fs_ops::spawn_detached(&mut cmd) {
            Ok(()) => started = true,
            Err(e) => last_err = Some(format!("{}: {e}", argv[0])),
        }
    }
    if started {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "no command".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifos_are_typed_without_opening_them() {
        let dir = std::env::temp_dir().join(format!("vexel-mime-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("pipe.txt");
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        // Would block forever if it opened the FIFO.
        assert_eq!(MimeDb::global().type_for_path(&p), "inode/fifo");
        assert!(crate::thumbs::decode_thumbnail(&p, 0, false).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_uri_matches_glib() {
        // Expected value from `gio info` (GLib's g_filename_to_uri).
        let p = Path::new("/u/a !\"#$%&'()*+,;=:@[]^`{|}~ü.txt");
        assert_eq!(
            file_uri(p),
            "file:///u/a%20!%22%23$%25&'()*+,%3B=:@%5B%5D%5E%60%7B%7C%7D~%C3%BC.txt"
        );
    }

    fn db() -> MimeDb {
        let mut db = MimeDb::default();
        db.add_globs2(
            "# comment\n50:text/x-rust:*.rs\n50:application/gzip:*.gz\n\
             50:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:Makefile:cs\n\
             50:text/x-readme:README*\n10:text/plain:*.txt\n80:image/png:*.png\n",
        );
        db.parents
            .insert("text/x-rust".into(), vec!["text/plain".into()]);
        db.aliases
            .insert("application/x-gzip".into(), "application/gzip".into());
        db
    }

    #[test]
    fn detects_by_suffix_literal_and_glob() {
        let db = db();
        assert_eq!(db.type_for_name("main.RS").as_deref(), Some("text/x-rust"));
        assert_eq!(
            db.type_for_name("a.tar.gz").as_deref(),
            Some("application/x-compressed-tar")
        );
        assert_eq!(
            db.type_for_name("x.gz").as_deref(),
            Some("application/gzip")
        );
        assert_eq!(
            db.type_for_name("Makefile").as_deref(),
            Some("text/x-makefile")
        );
        assert_eq!(db.type_for_name("makefile"), None);
        assert_eq!(
            db.type_for_name("README.md").as_deref(),
            Some("text/x-readme")
        );
        assert_eq!(db.type_for_name("noext"), None);
    }

    #[test]
    fn parents_end_in_generic_types() {
        let db = db();
        assert_eq!(
            db.with_parents("text/x-rust"),
            vec!["text/x-rust", "text/plain", "application/octet-stream"]
        );
        assert_eq!(db.with_parents("inode/directory"), vec!["inode/directory"]);
        assert_eq!(db.unalias("application/x-gzip"), "application/gzip");
    }

    #[test]
    fn glob_classes_and_wildcards() {
        assert!(glob_match("*.[ch]", "x.c"));
        assert!(!glob_match("*.[ch]", "x.o"));
        assert!(glob_match("[!a]*", "b"));
        assert!(glob_match("file?.txt", "file1.txt"));
        assert!(!glob_match("file?.txt", "file.txt"));
    }

    #[test]
    fn parses_desktop_entries() {
        let c = "[Desktop Entry]\nType=Application\nName=Viewer\nName[de]=Betrachter\n\
                 Exec=viewer --open %U\nMimeType=image/png;image/jpeg;\n\n[Desktop Action new]\nName=Other\n";
        let app = parse_desktop_entry("viewer.desktop", Path::new("/x"), c, "de_DE").unwrap();
        assert_eq!(app.name, "Betrachter");
        assert_eq!(app.mime_types, vec!["image/png", "image/jpeg"]);
        assert!(parse_desktop_entry(
            "h.desktop",
            Path::new("/x"),
            "[Desktop Entry]\nType=Link\nName=a\nExec=a",
            "en"
        )
        .is_none());
        assert!(parse_desktop_entry(
            "h.desktop",
            Path::new("/x"),
            "[Desktop Entry]\nType=Application\nName=a\nExec=a\nHidden=true",
            "en"
        )
        .is_none());
    }

    #[test]
    fn expands_field_codes() {
        let app = DesktopApp {
            id: "a.desktop".into(),
            name: "A".into(),
            exec: "\"/opt/my app/bin\" --title=%c %f".into(),
            mime_types: vec![],
            terminal: false,
            no_display: false,
            path: PathBuf::from("/a.desktop"),
        };
        let files = vec![PathBuf::from("/t/one two"), PathBuf::from("/t/b")];
        let argvs = expand_exec(&app, &files);
        assert_eq!(argvs.len(), 2);
        assert_eq!(argvs[0], vec!["/opt/my app/bin", "--title=A", "/t/one two"]);

        let multi = DesktopApp {
            exec: "x %U".into(),
            ..app.clone()
        };
        assert_eq!(
            expand_exec(&multi, &files),
            vec![vec!["x", "file:///t/one%20two", "file:///t/b"]]
        );
        let bare = DesktopApp {
            exec: "x --new".into(),
            ..app
        };
        assert_eq!(
            expand_exec(&bare, &files[..1]),
            vec![vec!["x", "--new", "/t/one two"]]
        );
    }

    #[test]
    fn mimeapps_parsing_and_writing() {
        let mut a = Associations::default();
        a.merge_file("[Default Applications]\nimage/png=a.desktop;b.desktop\n[Added Associations]\ntext/plain=e.desktop;\n[Removed Associations]\ntext/plain=bad.desktop\n");
        a.merge_file("[Default Applications]\nimage/png=z.desktop\n");
        assert_eq!(a.defaults["image/png"], vec!["a.desktop", "b.desktop"]);
        assert!(a.removed["text/plain"].contains("bad.desktop"));

        let out = with_default(
            "[Added Associations]\nx/y=q.desktop;\n\n[Default Applications]\nimage/png=old.desktop;\ntext/plain=t.desktop;\n",
            "image/png",
            "new.desktop",
        );
        assert!(out.contains("image/png=new.desktop;\n"));
        assert!(!out.contains("old.desktop"));
        assert!(out.contains("text/plain=t.desktop;"));
        assert!(out.contains("x/y=q.desktop;"));

        let fresh = with_default("", "a/b", "c.desktop");
        assert_eq!(fresh, "[Default Applications]\na/b=c.desktop;\n");
    }

    #[test]
    fn sniffs_text_vs_binary() {
        let dir = std::env::temp_dir().join(format!("vexel-mime-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("t"), "hällo\n").unwrap();
        fs::write(dir.join("b"), [0u8, 1, 2]).unwrap();
        assert_eq!(sniff_content(&dir.join("t")), TEXT_PLAIN);
        assert_eq!(sniff_content(&dir.join("b")), OCTET_STREAM);
        let _ = fs::remove_dir_all(dir);
    }
}
