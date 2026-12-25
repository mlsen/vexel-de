use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Debug, Clone)]
pub struct DesktopApp {
    pub name: String,
    pub comment: String,
    pub exec: String,
    pub badge: String,
    pub icon: String,
    pub desktop_id: String,
    /// Additional searchable names (English `Name`, `GenericName`, executable name)
    /// so apps can be found by English names even when the UI locale is non-English.
    pub alt_names: Vec<String>,
    /// Additional searchable keywords & English descriptions (`Comment`, `Keywords`, synonyms).
    pub keywords: String,
}

fn push_unique_term(list: &mut Vec<String>, primary: &str, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(primary) {
        return;
    }
    if !list
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        list.push(trimmed.to_string());
    }
}

fn builtin_vexel_app(
    key_prefix: &str,
    exec: &str,
    badge: &str,
    icon: &str,
    desktop_id: &str,
    extra_aliases: &[&str],
    extra_keywords: &str,
) -> DesktopApp {
    let name_key = format!("shell.apps.{key_prefix}_name");
    let comment_key = format!("shell.apps.{key_prefix}_comment");
    let name = vexel_i18n::t(&name_key);
    let comment = vexel_i18n::t(&comment_key);
    let en_name = vexel_i18n::t_en(&name_key);
    let en_comment = vexel_i18n::t_en(&comment_key);

    let mut alt_names = Vec::new();
    push_unique_term(&mut alt_names, &name, &en_name);
    for alias in extra_aliases {
        push_unique_term(&mut alt_names, &name, alias);
    }

    let mut kw_parts: Vec<&str> = Vec::new();
    if !en_comment.is_empty() && !en_comment.eq_ignore_ascii_case(&comment) {
        kw_parts.push(&en_comment);
    }
    if !extra_keywords.is_empty() {
        kw_parts.push(extra_keywords);
    }

    DesktopApp {
        name,
        comment,
        exec: exec.to_string(),
        badge: badge.to_string(),
        icon: icon.to_string(),
        desktop_id: desktop_id.to_string(),
        alt_names,
        keywords: kw_parts.join(" "),
    }
}

/// Prefix the parser puts in front of `Terminal=true` apps.
pub const TERMINAL_WRAP: &str = "vexel-term -e ";

/// The program of a command line: its first word, or the whole double-quoted first
/// argument when the path contains spaces (`"/opt/My App/run" --flag`).
pub fn exec_program(exec: &str) -> &str {
    let t = exec.trim_start();
    if let Some(rest) = t.strip_prefix('"') {
        return rest.split('"').next().unwrap_or(rest);
    }
    t.split_whitespace().next().unwrap_or("")
}

/// File name of the program an app really runs: the wrapped command for
/// `Terminal=true` apps (never the terminal itself), without its directory.
pub fn app_program(exec: &str) -> &str {
    let inner = exec.trim_start();
    let inner = inner.strip_prefix(TERMINAL_WRAP).unwrap_or(inner);
    let prog = exec_program(inner);
    prog.rsplit('/').next().unwrap_or(prog)
}

/// `hay` ends with `.<suffix>` (ASCII case-insensitive), e.g. `org.kde.dolphin` / `dolphin`.
pub fn has_dot_suffix(hay: &str, suffix: &str) -> bool {
    if suffix.is_empty() || hay.len() <= suffix.len() {
        return false;
    }
    let cut = hay.len() - suffix.len();
    hay.is_char_boundary(cut)
        && hay.as_bytes()[cut - 1] == b'.'
        && hay[cut..].eq_ignore_ascii_case(suffix)
}

/// Matches a window `app_id` or pinned command (e.g. `vexel-term`, `firefox`, `org.telegram.desktop`,
/// `flatpak run org.x.App`) against discovered `.desktop` entries so taskbar/launcher can show
/// real icons & names.
///
/// The criteria are tried strictly in order of how specific they are. A shared first word
/// (`flatpak run …`, `vexel-term -e …`, `steam steam://…`) must never make one app stand in
/// for another, so a multi-word command only falls back to its program when that is
/// unambiguous.
pub fn find_app_for_id<'a>(apps: &'a [DesktopApp], needle: &str) -> Option<&'a DesktopApp> {
    let q = needle.trim();
    if q.is_empty() {
        return None;
    }
    // 1. The exact command line (how "pin to taskbar" stores an app).
    if let Some(app) = apps.iter().find(|a| a.exec.eq_ignore_ascii_case(q)) {
        return Some(app);
    }
    // 2. The desktop file id (what well-behaved Wayland apps use as app_id).
    if let Some(app) = apps.iter().find(|a| a.desktop_id.eq_ignore_ascii_case(q)) {
        return Some(app);
    }
    // 3. The program.
    let q_prog = app_program(q);
    if !q_prog.is_empty() {
        let same_prog = |a: &&DesktopApp| app_program(&a.exec).eq_ignore_ascii_case(q_prog);
        if !q.contains(char::is_whitespace) {
            if let Some(app) = apps.iter().find(same_prog) {
                return Some(app);
            }
        } else {
            // A command line with arguments: the app that is just this program, else the
            // only app that runs it.
            if let Some(app) = apps.iter().find(|a| a.exec.eq_ignore_ascii_case(q_prog)) {
                return Some(app);
            }
            let mut candidates = apps.iter().filter(same_prog);
            if let (Some(app), None) = (candidates.next(), candidates.next()) {
                return Some(app);
            }
        }
    }
    // 4. The display name, then reverse-DNS ids against short ones (either way round).
    apps.iter()
        .find(|a| a.name.eq_ignore_ascii_case(q))
        .or_else(|| apps.iter().find(|a| has_dot_suffix(q, &a.desktop_id)))
        .or_else(|| apps.iter().find(|a| has_dot_suffix(&a.desktop_id, q)))
}

/// Whether two pinned-app keys / command lines / app ids mean the same app.
pub fn same_app(apps: &[DesktopApp], a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match (find_app_for_id(apps, a), find_app_for_id(apps, b)) {
        (Some(x), Some(y)) => std::ptr::eq(x, y),
        (None, None) => app_program(a).eq_ignore_ascii_case(app_program(b)),
        _ => false,
    }
}

/// The apps that come with the desktop. Anything else has to be found as a launcher: an
/// entry for a program that is not installed would do nothing when clicked.
pub fn builtin_apps() -> Vec<DesktopApp> {
    vec![
        builtin_vexel_app(
            "term",
            "vexel-term",
            ">_",
            "utilities-terminal",
            "vexel-term",
            &["Terminal", "Console", "Shell"],
            "command line bash zsh",
        ),
        builtin_vexel_app(
            "files",
            "vexel-files",
            "FS",
            "system-file-manager",
            "vexel-files",
            &["Files", "File Manager", "Explorer"],
            "folders directories browser",
        ),
        builtin_vexel_app(
            "view",
            "vexel-view",
            "IM",
            "image-x-generic",
            "vexel-view",
            &["Image Viewer", "Photos"],
            "pictures gallery png jpg",
        ),
        builtin_vexel_app(
            "taskmgr",
            "vexel-taskmgr",
            "TM",
            "utilities-system-monitor",
            "vexel-taskmgr",
            &["Task Manager", "System Monitor"],
            "processes cpu memory ram performance",
        ),
        builtin_vexel_app(
            "settings",
            "vexel-settings",
            "ST",
            "preferences-system",
            "vexel-settings",
            &[
                "Settings",
                "Preferences",
                "System Settings",
                "Control Center",
            ],
            "config theme display monitor wifi bluetooth audio keyboard",
        ),
        builtin_vexel_app(
            "shot",
            "vexel-shot",
            "SS",
            "applets-screenshooter",
            "vexel-shot",
            &["Screenshot", "Screen Capture", "Snipping Tool"],
            "capture region screen",
        ),
        builtin_vexel_app(
            "clip",
            "vexel-clip",
            "CB",
            "edit-paste",
            "vexel-clip",
            &["Clipboard", "Clipboard Manager"],
            "copy paste history",
        ),
        builtin_vexel_app(
            "edit",
            "vexel-edit",
            "ED",
            "accessories-text-editor",
            "vexel-edit",
            &["Editor", "Text Editor", "Notepad"],
            "notes code plain text",
        ),
        builtin_vexel_app(
            "store",
            "vexel-store",
            "ST",
            "system-software-install",
            "vexel-store",
            &["Software", "App Store", "Package Manager"],
            "install apps packages updates",
        ),
        builtin_vexel_app(
            "disk",
            "vexel-disk",
            "DK",
            "drive-harddisk",
            "vexel-disk",
            &[
                "Disk Usage",
                "Storage Analyzer",
                "Baobab",
                "Speicherplatz",
                "Aufräumen",
            ],
            "disk space storage cleanup treemap sunburst cache nix gc",
        ),
    ]
}

/// Scan on demand, with at most one worker. A locale change or installation
/// during a scan invalidates it and schedules one pass over the newest files.
#[derive(Default)]
pub struct AppScan {
    pending: Option<Receiver<Vec<DesktopApp>>>,
    again: bool,
}

impl AppScan {
    pub fn request(&mut self) {
        self.again = true;
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn poll(&mut self) -> Option<Vec<DesktopApp>> {
        self.poll_with(scan_desktop_apps)
    }

    fn poll_with(
        &mut self,
        scan: impl FnOnce() -> Vec<DesktopApp> + Send + 'static,
    ) -> Option<Vec<DesktopApp>> {
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Err(TryRecvError::Empty) => return None,
                result => result,
            };
            self.pending = None;
            if !self.again {
                return result.ok();
            }
        }
        if std::mem::take(&mut self.again) {
            let (tx, rx) = mpsc::channel();
            match std::thread::Builder::new()
                .name("vexel-apps".into())
                .spawn(move || {
                    let _ = tx.send(scan());
                    crate::wake::notify();
                }) {
                Ok(_) => self.pending = Some(rx),
                Err(err) => tracing::warn!(error = %err, "could not start desktop entry scan"),
            }
        }
        None
    }
}

/// Scans standard XDG and NixOS application directories.
pub fn scan_desktop_apps() -> Vec<DesktopApp> {
    let mut apps = builtin_apps();
    let builtin_count = apps.len();
    let mut seen_names: HashSet<String> = HashSet::new();
    for a in &apps {
        seen_names.insert(a.name.to_ascii_lowercase());
        seen_names.insert(a.desktop_id.to_ascii_lowercase());
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(data_home) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(data_home).join("applications"));
    }
    if let Ok(home) = env::var("HOME") {
        let home_path = PathBuf::from(&home);
        dirs.push(home_path.join(".local/share/applications"));
        dirs.push(home_path.join(".nix-profile/share/applications"));
        dirs.push(home_path.join(".local/state/nix/profiles/profile/share/applications"));
    }
    if let Ok(xdg) = env::var("XDG_DATA_DIRS") {
        for part in xdg.split(':').filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(part).join("applications"));
        }
    }
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs.push(PathBuf::from("/run/current-system/sw/share/applications"));

    let desktops = current_desktops();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    // Desktop file ids already decided by a directory of higher precedence. A user copy
    // with `Hidden=true` / `NoDisplay=true` in ~/.local/share/applications is the standard
    // way to hide a system entry, so even files that yield no app claim their id.
    let mut seen_ids: HashSet<String> = HashSet::new();
    for dir in dirs {
        if !visited_dirs.insert(dir.clone()) {
            continue;
        }
        for (file_id, path) in desktop_files(&dir) {
            if !seen_ids.insert(file_id.to_ascii_lowercase()) {
                continue;
            }
            if let Some(app) = parse_desktop_file(&path, &file_id, &desktops) {
                let name_key = app.name.to_ascii_lowercase();
                let id_key = app.desktop_id.to_ascii_lowercase();
                if !seen_names.contains(&name_key) && !seen_names.contains(&id_key) {
                    seen_names.insert(name_key);
                    seen_names.insert(id_key);
                    apps.push(app);
                }
            }
        }
    }

    // Keep pinned VEXEL core apps first, sort remaining alphabetically
    if apps.len() > builtin_count {
        apps[builtin_count..].sort_by_key(|a| a.name.to_lowercase());
    }
    apps
}

/// How deep launchers may lie below an `applications` directory. Wine mirrors the Windows
/// start menu there: `wine/Programs/<vendor>/<app>.desktop`.
const APPLICATIONS_DEPTH: usize = 8;

/// All launchers below `root` with their desktop file id: the path from `root` with `-`
/// between the directories (`wine/Programs/Foo.desktop` is `wine-Programs-Foo`).
fn desktop_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    // Real paths of the directories read, so that a link back up does not go in circles.
    let mut read: HashSet<PathBuf> = HashSet::new();
    let mut level: Vec<(String, PathBuf)> = vec![(String::new(), root.to_path_buf())];
    for _ in 0..APPLICATIONS_DEPTH {
        let mut below = Vec::new();
        for (prefix, dir) in level {
            if !fs::canonicalize(&dir).is_ok_and(|real| read.insert(real)) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if let Some(stem) = name.strip_suffix(".desktop") {
                    found.push((format!("{prefix}{stem}"), path));
                } else if entry.file_type().is_ok_and(|t| !t.is_file()) && path.is_dir() {
                    below.push((format!("{prefix}{name}-"), path));
                }
            }
        }
        level = below;
    }
    found
}

/// Desktop names of the running session (`XDG_CURRENT_DESKTOP`, colon-separated).
fn current_desktops() -> Vec<String> {
    let from_env: Vec<String> = env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if from_env.is_empty() {
        vec!["VEXEL".to_string()]
    } else {
        from_env
    }
}

/// `OnlyShowIn` / `NotShowIn` check: e.g. Cinnamon's or XFCE's settings panels are only
/// meant for their own desktop and must not fill the VEXEL start menu.
fn shown_in_desktop(
    only_show_in: Option<&str>,
    not_show_in: Option<&str>,
    desktops: &[String],
) -> bool {
    let lists = |list: &str| {
        list.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .any(|d| desktops.iter().any(|cur| cur.eq_ignore_ascii_case(d)))
    };
    if let Some(only) = only_show_in {
        if !lists(only) {
            return false;
        }
    }
    !not_show_in.is_some_and(lists)
}

/// `TryExec` check: the program exists and is executable (absolute path or via `PATH`).
fn try_exec_available(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let program = program.trim().trim_matches('"');
    if program.is_empty() {
        return true;
    }
    let is_exec = |p: &std::path::Path| {
        p.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if program.contains('/') {
        return is_exec(std::path::Path::new(program));
    }
    env::var_os("PATH")
        .map(|path| env::split_paths(&path).any(|dir| is_exec(&dir.join(program))))
        .unwrap_or(false)
}

fn parse_desktop_file(path: &Path, file_id: &str, desktops: &[String]) -> Option<DesktopApp> {
    let content = vexel_protocol::sys::files::read_desktop_entry(path).ok()?;
    let mut in_entry = false;
    let mut localized_fields: Vec<(String, String)> = Vec::new();
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut is_app = false;
    let mut hidden = false;
    let mut terminal = false;
    let mut only_show_in: Option<String> = None;
    let mut not_show_in: Option<String> = None;
    let mut try_exec: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" => is_app = val == "Application",
            "Exec" if exec.is_none() => exec = Some(clean_exec(&unescape_value(val))),
            "Icon" if icon.is_none() => icon = Some(val.to_string()),
            "NoDisplay" | "Hidden" if val.eq_ignore_ascii_case("true") => hidden = true,
            "Terminal" if val.eq_ignore_ascii_case("true") => terminal = true,
            "OnlyShowIn" => only_show_in = Some(val.to_string()),
            "NotShowIn" => not_show_in = Some(val.to_string()),
            "TryExec" => try_exec = Some(val.to_string()),
            k if k == "Name"
                || k.starts_with("Name[")
                || k == "GenericName"
                || k.starts_with("GenericName[")
                || k == "Comment"
                || k.starts_with("Comment[")
                || k == "Keywords"
                || k.starts_with("Keywords[") =>
            {
                localized_fields.push((k.to_string(), val.to_string()));
            }
            _ => {}
        }
    }

    if !is_app || hidden {
        return None;
    }
    if !shown_in_desktop(only_show_in.as_deref(), not_show_in.as_deref(), desktops) {
        return None;
    }
    if !try_exec.as_deref().is_none_or(try_exec_available) {
        return None;
    }
    let name = vexel_i18n::pick_desktop_localized(&localized_fields, "Name")?.to_string();
    let raw_exec = exec?;
    if raw_exec.is_empty() {
        return None;
    }

    // Binary name for search aliases: the app's own binary, never the `vexel-term -e`
    // wrapper (otherwise every Terminal=true app, e.g. htop, matches "term" like a terminal).
    let exec_base = Some(app_program(&raw_exec).to_string()).filter(|b| !b.is_empty());
    let final_exec = if terminal {
        format!("{TERMINAL_WRAP}{raw_exec}")
    } else {
        raw_exec
    };

    let badge = make_badge(&name);
    let comment = vexel_i18n::pick_desktop_localized(&localized_fields, "Comment")
        .map(str::to_string)
        .unwrap_or_else(|| vexel_i18n::t("shell.launch_app_fallback"));
    let desktop_id = file_id.to_string();

    // Collect English/unlocalized Name, GenericName, Comment & Keywords so apps remain
    // searchable by their English names even when the active UI locale is German (or others).
    let mut alt_names: Vec<String> = Vec::new();
    let mut kw_parts: Vec<String> = Vec::new();

    if let Some(loc_gen) = vexel_i18n::pick_desktop_localized(&localized_fields, "GenericName") {
        push_unique_term(&mut alt_names, &name, loc_gen);
    }
    if let Some(loc_kw) = vexel_i18n::pick_desktop_localized(&localized_fields, "Keywords") {
        kw_parts.push(loc_kw.replace(';', " "));
    }
    for (k, v) in &localized_fields {
        if k == "Name"
            || k == "Name[en]"
            || k.starts_with("Name[en_")
            || k.starts_with("Name[en-")
            || k == "GenericName"
            || k == "GenericName[en]"
            || k.starts_with("GenericName[en_")
            || k.starts_with("GenericName[en-")
        {
            push_unique_term(&mut alt_names, &name, v);
        } else if k == "Comment"
            || k == "Comment[en]"
            || k.starts_with("Comment[en_")
            || k.starts_with("Comment[en-")
        {
            if !v.eq_ignore_ascii_case(&comment) {
                kw_parts.push(v.clone());
            }
        } else if k == "Keywords"
            || k == "Keywords[en]"
            || k.starts_with("Keywords[en_")
            || k.starts_with("Keywords[en-")
        {
            kw_parts.push(v.replace(';', " "));
        }
    }
    if let Some(base) = &exec_base {
        push_unique_term(&mut alt_names, &name, base);
    }

    Some(DesktopApp {
        name,
        comment,
        exec: final_exec,
        badge,
        icon: icon.unwrap_or_default(),
        desktop_id,
        alt_names,
        keywords: kw_parts.join(" "),
    })
}

/// Undoes the escaping every desktop entry value has; the quoting of `Exec` comes on top of
/// it (Wine writes a blank in a Windows path as `\\\\ `).
fn unescape_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            // Not an escape of this kind (a file that quotes only once): leave it alone.
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

/// Splits an `Exec` value at unquoted whitespace. The pieces keep their quotes and
/// backslashes: the WM does the real shell-style splitting when it spawns the command.
fn split_exec_tokens(raw: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let (mut in_single, mut in_double, mut escaped) = (false, false, false);
    for (i, ch) in raw.char_indices() {
        if ch.is_whitespace() && !in_single && !in_double && !escaped {
            if let Some(st) = start.take() {
                tokens.push(&raw[st..i]);
            }
            continue;
        }
        start.get_or_insert(i);
        if escaped {
            escaped = false;
        } else if ch == '\\' && !in_single {
            escaped = true;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '"' && !in_single {
            in_double = !in_double;
        }
    }
    if let Some(st) = start {
        tokens.push(&raw[st..]);
    }
    tokens
}

/// Removes the desktop-entry field codes (`%u`, `%F`, `%i`, …) from one `Exec` token;
/// `%%` (a literal percent sign) is left for the WM to unescape.
fn strip_field_codes(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.peek() {
            Some('%') => {
                chars.next();
                out.push_str("%%");
            }
            Some(c) if "uUfFickdDnNvm".contains(*c) => {
                chars.next();
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Prepares an `Exec` value for launching: drops the field codes and keeps everything
/// else verbatim, quotes included, so arguments with spaces (`"/opt/My App/run"`,
/// Wine's `"C:\\Program Files\\…"`) reach the program in one piece.
fn clean_exec(raw: &str) -> String {
    split_exec_tokens(raw)
        .into_iter()
        .map(strip_field_codes)
        .filter(|tok| !tok.is_empty() && tok != "\"\"")
        .collect::<Vec<_>>()
        .join(" ")
}

fn make_badge(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.contains("term") || lower.contains("foot") || lower.contains("alacritty") {
        return ">_".to_string();
    }
    if lower.contains("file") || lower.contains("nemo") || lower.contains("thunar") {
        return "FS".to_string();
    }
    if lower.contains("firefox") || lower.contains("chrom") || lower.contains("browser") {
        return "WB".to_string();
    }
    let letters: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .collect();
    if letters.is_empty() {
        "AP".to_string()
    } else {
        letters.to_ascii_uppercase()
    }
}

/// Contiguous / word-boundary score (no scattered subsequence matching).
/// Used for long descriptions & keywords so short queries like `"set"` do not
/// falsely match unrelated descriptions containing `s ... e ... t`.
pub fn substring_score(query: &str, haystack: &str) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let h = haystack.to_lowercase();
    if h == q {
        return Some(1000);
    }
    if h.starts_with(&q) {
        return Some(750 - h.len() as i32);
    }
    let mut best_word: Option<i32> = None;
    for word in h.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        if word == q {
            best_word = Some(best_word.unwrap_or(i32::MIN).max(850 - h.len() as i32));
        } else if word.starts_with(&q) {
            best_word = Some(best_word.unwrap_or(i32::MIN).max(650 - h.len() as i32));
        }
    }
    if let Some(ws) = best_word {
        return Some(ws);
    }
    h.find(&q).map(|pos| 500 - pos as i32 * 2)
}

/// Simple fuzzy score (higher = better match, None = no match).
pub fn fuzzy_score(query: &str, haystack: &str) -> Option<i32> {
    if let Some(s) = substring_score(query, haystack) {
        return Some(s);
    }
    let q = query.trim().to_lowercase();
    let h = haystack.to_lowercase();
    // Ordered subsequence fuzzy match
    let mut hi = h.chars();
    let mut matched = 0;
    for qc in q.chars() {
        if hi.any(|hc| hc == qc) {
            matched += 1;
        } else {
            return None;
        }
    }
    Some(200 + matched * 5 - h.len() as i32)
}

/// Scores a [`DesktopApp`] against `query`, matching localized names, English aliases
/// (`alt_names`), `desktop_id`, comments, and XDG `Keywords` with sensible priority.
pub fn score_desktop_app(query: &str, app: &DesktopApp) -> Option<i32> {
    let q = query.trim();
    if q.is_empty() {
        return Some(0);
    }
    let mut best: Option<i32> = None;
    let mut consider = |score: Option<i32>, bonus: i32| {
        if let Some(s) = score {
            let total = s + bonus;
            best = Some(best.map_or(total, |prev| prev.max(total)));
        }
    };

    consider(fuzzy_score(q, &app.name), 120);
    for alt in &app.alt_names {
        consider(fuzzy_score(q, alt), 100);
    }
    if !app.desktop_id.is_empty() {
        consider(fuzzy_score(q, &app.desktop_id), 60);
    }
    // Description/keyword-only hits rank clearly below any substring/word-prefix hit in a
    // name (name word prefix >= ~650+bonus, comment word match <= ~850-len-250).
    if !app.comment.is_empty() {
        consider(substring_score(q, &app.comment), -250);
    }
    if !app.keywords.is_empty() {
        consider(substring_score(q, &app.keywords), -270);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vexel() -> Vec<String> {
        vec!["VEXEL".to_string()]
    }

    fn app(name: &str, exec: &str, desktop_id: &str) -> DesktopApp {
        DesktopApp {
            name: name.into(),
            comment: String::new(),
            exec: exec.into(),
            badge: String::new(),
            icon: String::new(),
            desktop_id: desktop_id.into(),
            alt_names: Vec::new(),
            keywords: String::new(),
        }
    }

    fn sample_apps() -> Vec<DesktopApp> {
        vec![
            app("VEXEL Terminal", "vexel-term", "vexel-term"),
            app("Terminal (foot)", "foot -f monospace:size=11", "foot"),
            app("Btop", "vexel-term -e btop", "btop"),
            app("Htop", "vexel-term -e htop", "htop"),
            app(
                "Discord",
                "flatpak run com.discordapp.Discord",
                "com.discordapp.Discord",
            ),
            app(
                "Signal",
                "flatpak run org.signal.Signal",
                "org.signal.Signal",
            ),
            app("Firefox", "firefox", "firefox"),
            app("Files", "nautilus --new-window", "org.gnome.Nautilus"),
        ]
    }

    #[test]
    fn refreshes_during_a_scan_discard_the_stale_result_and_start_one_more_pass() {
        let (tx, rx) = mpsc::channel();
        let mut scan = AppScan {
            pending: Some(rx),
            again: false,
        };
        for _ in 0..50 {
            scan.request();
            assert!(scan.poll_with(|| panic!("parallel scan")).is_none());
        }
        tx.send(Vec::new()).unwrap();
        assert!(scan.poll_with(builtin_apps).is_none());
        assert!(scan.busy());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(apps) = scan.poll_with(|| panic!("unrequested extra scan")) {
                assert!(!apps.is_empty());
                break;
            }
            assert!(std::time::Instant::now() < end);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!scan.busy());
        assert!(scan
            .poll_with(|| panic!("unrequested extra scan"))
            .is_none());
        assert!(!scan.busy());
    }

    #[test]
    fn apps_sharing_a_launcher_word_are_not_confused() {
        let apps = sample_apps();
        let name = |needle: &str| find_app_for_id(&apps, needle).map(|a| a.name.as_str());
        // Pinned keys are full command lines: each resolves to its own entry, not to the
        // first app that happens to start with `flatpak` / `vexel-term`.
        assert_eq!(name("flatpak run org.signal.Signal"), Some("Signal"));
        assert_eq!(name("vexel-term -e htop"), Some("Htop"));
        assert_eq!(name("vexel-term"), Some("VEXEL Terminal"));
        // Window app ids.
        assert_eq!(name("org.signal.Signal"), Some("Signal"));
        assert_eq!(name("foot"), Some("Terminal (foot)"));
        assert_eq!(name("nautilus"), Some("Files"));
        assert_eq!(name("org.mozilla.firefox"), Some("Firefox"));
        // Hand-written pins with arguments borrow the app's icon, but only if unambiguous.
        assert_eq!(name("firefox --private-window"), Some("Firefox"));
        assert_eq!(name("foot -e tmux"), Some("Terminal (foot)"));
        assert_eq!(name("flatpak run org.unknown.App"), None);
        assert_eq!(name("Firefox"), Some("Firefox"));
        assert_eq!(name("  "), None);
    }

    #[test]
    fn pinned_identity_distinguishes_terminal_and_flatpak_apps() {
        let apps = sample_apps();
        assert!(!same_app(&apps, "vexel-term", "vexel-term -e htop"));
        assert!(!same_app(&apps, "vexel-term -e btop", "vexel-term -e htop"));
        assert!(!same_app(
            &apps,
            "flatpak run com.discordapp.Discord",
            "flatpak run org.signal.Signal"
        ));
        // Same app under different spellings: config key, command line, window app id.
        assert!(same_app(&apps, "foot", "foot -f monospace:size=11"));
        assert!(same_app(
            &apps,
            "org.gnome.Nautilus",
            "nautilus --new-window"
        ));
        assert!(same_app(&apps, "FIREFOX", "firefox"));
        // Nothing installed for either: compare the programs.
        assert!(same_app(&apps, "mytool --flag", "mytool"));
        assert!(!same_app(&apps, "mytool", "othertool"));
        assert!(!same_app(&apps, "", "firefox"));
    }

    #[test]
    fn exec_keeps_quoted_arguments_and_drops_field_codes() {
        assert_eq!(clean_exec("firefox %u"), "firefox");
        assert_eq!(clean_exec("gimp-2.10   %U"), "gimp-2.10");
        assert_eq!(
            clean_exec(r#""/opt/My App/run" --name "Two Words" %F"#),
            r#""/opt/My App/run" --name "Two Words""#
        );
        assert_eq!(
            clean_exec(r#"env WINEPREFIX="/home/u/.wine" wine "C:\\Program Files\\App\\app.exe""#),
            r#"env WINEPREFIX="/home/u/.wine" wine "C:\\Program Files\\App\\app.exe""#
        );
        assert_eq!(clean_exec("app --file=%f --icon %i"), "app --file= --icon");
        assert_eq!(clean_exec("printf 100%% %c"), "printf 100%%");
        assert_eq!(
            exec_program(r#""/opt/My App/run" --flag"#),
            "/opt/My App/run"
        );
        assert_eq!(app_program(r#""/opt/My App/run" --flag"#), "run");
        assert_eq!(app_program("vexel-term -e /usr/bin/htop -d 5"), "htop");
    }

    #[test]
    fn entries_for_other_desktops_are_hidden() {
        let here = vexel();
        assert!(shown_in_desktop(None, None, &here));
        assert!(shown_in_desktop(Some("GNOME;VEXEL;"), None, &here));
        assert!(!shown_in_desktop(Some("X-Cinnamon;"), None, &here));
        assert!(!shown_in_desktop(Some("XFCE"), None, &here));
        assert!(!shown_in_desktop(None, Some("KDE;vexel;"), &here));
        assert!(shown_in_desktop(None, Some("KDE;"), &here));
        let both = vec!["VEXEL".to_string(), "GNOME".to_string()];
        assert!(shown_in_desktop(Some("GNOME;"), None, &both));

        let dir =
            std::env::temp_dir().join(format!("vexel-shell-apps-show-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("cinnamon-settings-panel.desktop");
        fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Panel\nExec=cinnamon-settings panel\nOnlyShowIn=X-Cinnamon;\n",
        )
        .unwrap();
        assert!(parse_desktop_file(&file, "show", &here).is_none());
        assert!(parse_desktop_file(&file, "show", &["X-Cinnamon".to_string()]).is_some());

        let file = dir.join("missing-binary.desktop");
        fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Ghost\nExec=ghost\nTryExec=/nonexistent/vexel-test-ghost\n",
        )
        .unwrap();
        assert!(parse_desktop_file(&file, "show", &here).is_none());
        let file = dir.join("present-binary.desktop");
        fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Shell\nExec=sh\nTryExec=/bin/sh\n",
        )
        .unwrap();
        assert!(parse_desktop_file(&file, "show", &here).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_german_settings_app_via_english_query() {
        let _prev = vexel_i18n::current_locale();
        vexel_i18n::set_locale("de");
        let apps = scan_desktop_apps();
        let settings = apps
            .iter()
            .find(|a| a.desktop_id == "vexel-settings")
            .expect("vexel-settings builtin present");
        let en_score = score_desktop_app("Settings", settings).expect("English query matches");
        let de_score = score_desktop_app("Einstellungen", settings).expect("German query matches");
        assert!(
            en_score > 800,
            "expected high score for English 'Settings', got {en_score}"
        );
        assert!(
            de_score > 800,
            "expected high score for German 'Einstellungen', got {de_score}"
        );
    }

    #[test]
    fn desktop_file_parser_retains_english_aliases_and_keywords() {
        let dir = std::env::temp_dir().join("vexel-shell-apps-test");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("org.example.calc.desktop");
        fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Calculator\nName[de]=Taschenrechner\nGenericName=Math Utility\nComment=Perform arithmetic\nComment[de]=Rechnen\nKeywords=math;calc;\nExec=gnome-calculator %u\nIcon=accessories-calculator\n",
        )
        .unwrap();

        vexel_i18n::set_locale("de");
        let app =
            parse_desktop_file(&file, "org.example.app", &vexel()).expect("parsed desktop app");
        assert_eq!(app.name, "Taschenrechner");
        assert!(score_desktop_app("Calculator", &app).is_some());
        assert!(score_desktop_app("Taschenrechner", &app).is_some());
        assert!(score_desktop_app("math", &app).is_some());

        let _ = fs::remove_file(&file);
    }

    #[test]
    fn launchers_in_subdirectories_are_found() {
        let root =
            std::env::temp_dir().join(format!("vexel-shell-apps-sub-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let programs = root.join("wine/Programs/Vendor");
        fs::create_dir_all(&programs).unwrap();
        fs::write(root.join("top.desktop"), "").unwrap();
        fs::write(root.join("mimeinfo.cache"), "").unwrap();
        let file = programs.join("My App.desktop");
        fs::write(
            &file,
            concat!(
                "[Desktop Entry]\nType=Application\nName=My App\n",
                r#"Exec=env "WINEPREFIX=/home/u/.wine" wine C:\\\\ProgramData\\\\Start\\ Menu\\\\My\\ App.lnk"#,
                "\n"
            ),
        )
        .unwrap();
        // Links that lead back up must not end in a loop or in the same launcher twice.
        std::os::unix::fs::symlink(&root, root.join("wine/loop")).unwrap();
        std::os::unix::fs::symlink(&programs, programs.join("self")).unwrap();

        let mut found = desktop_files(&root);
        found.sort();
        let ids: Vec<&str> = found.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["top", "wine-Programs-Vendor-My App"]);

        let app = parse_desktop_file(&file, ids[1], &vexel()).unwrap();
        assert_eq!(app.desktop_id, "wine-Programs-Vendor-My App");
        assert_eq!(
            app.exec,
            r#"env "WINEPREFIX=/home/u/.wine" wine C:\\ProgramData\\Start\ Menu\\My\ App.lnk"#
        );
        // The path stays one argument.
        assert_eq!(split_exec_tokens(&app.exec).len(), 4);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_programs_of_the_desktop_itself_are_listed_unseen() {
        for app in builtin_apps() {
            assert!(app.exec.starts_with("vexel-"), "{}", app.exec);
        }
    }

    #[test]
    fn name_matches_outrank_description_and_keyword_hits() {
        let app = |name: &str, comment: &str, keywords: &str, alt: &[&str]| DesktopApp {
            name: name.into(),
            alt_names: alt.iter().map(|a| a.to_string()).collect(),
            comment: comment.into(),
            keywords: keywords.into(),
            exec: String::new(),
            icon: String::new(),
            desktop_id: String::new(),
            badge: String::new(),
        };
        let term = app("VEXEL Terminal", "Shell", "", &["Terminal"]);
        let foot = app(
            "Terminal (foot)",
            "Wayland terminal",
            "terminal shell",
            &["foot"],
        );
        let htop = app(
            "Htop",
            "Show system processes in a terminal",
            "term system process",
            &["htop"],
        );
        let t = score_desktop_app("term", &term).unwrap();
        let f = score_desktop_app("term", &foot).unwrap();
        let h = score_desktop_app("term", &htop).unwrap();
        assert!(t > h && f > h, "terminal {t} / foot {f} must beat htop {h}");
    }

    #[test]
    fn terminal_apps_are_not_aliased_to_the_terminal_wrapper() {
        let dir = std::env::temp_dir().join("vexel-shell-apps-test-term");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("htop.desktop");
        fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Htop\nComment=Show System Processes\nExec=htop\nTerminal=true\n",
        )
        .unwrap();
        let app =
            parse_desktop_file(&file, "org.example.app", &vexel()).expect("parsed desktop app");
        assert_eq!(app.exec, "vexel-term -e htop");
        assert!(!app.alt_names.iter().any(|a| a.contains("vexel-term")));
        assert!(score_desktop_app("term", &app).is_none());
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn comment_subsequence_does_not_create_false_positives() {
        let app = DesktopApp {
            name: "VEXEL Task Manager".into(),
            alt_names: vec![],
            comment: "Processes, live CPU/RAM graphs & VEXEL PSS telemetry".into(),
            keywords: "system;monitor;".into(),
            exec: "vexel-taskmgr".into(),
            icon: "utilities-system-monitor".into(),
            desktop_id: "vexel-taskmgr".into(),
            badge: "TM".into(),
        };
        assert!(
            score_desktop_app("set", &app).is_none(),
            "'set' must not falsely match unrelated description via scattered subsequence"
        );
        assert!(score_desktop_app("telemetry", &app).is_some());
    }
}
