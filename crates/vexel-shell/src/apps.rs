use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::PathBuf;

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

/// Matches a window `app_id` or pinned command (e.g. `vexel-term`, `firefox`, `org.telegram.desktop`)
/// against discovered `.desktop` entries so taskbar/launcher can show real icons & names.
pub fn find_app_for_id<'a>(apps: &'a [DesktopApp], needle: &str) -> Option<&'a DesktopApp> {
    let q = needle.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    let q_bin = q.split_whitespace().next().unwrap_or(&q);
    apps.iter().find(|a| {
        a.exec.eq_ignore_ascii_case(&q)
            || a.exec
                .split_whitespace()
                .next()
                .map(|b| b.eq_ignore_ascii_case(q_bin))
                .unwrap_or(false)
            || a.desktop_id.eq_ignore_ascii_case(&q)
            || a.name.eq_ignore_ascii_case(&q)
            || (!a.desktop_id.is_empty()
                && q.ends_with(&format!(".{}", a.desktop_id.to_ascii_lowercase())))
    })
}

/// Scans standard XDG & NixOS `.desktop` directories once on startup.
pub fn scan_desktop_apps() -> Vec<DesktopApp> {
    let mut apps = vec![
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
        builtin_vexel_app(
            "foot",
            "foot -f monospace:size=11",
            "FT",
            "foot",
            "foot",
            &["Foot Terminal"],
            "terminal shell",
        ),
    ];

    let builtin_count = apps.len();
    let mut seen_names: HashSet<String> = HashSet::new();
    for a in &apps {
        seen_names.insert(a.name.to_ascii_lowercase());
        seen_names.insert(a.desktop_id.to_ascii_lowercase());
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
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

    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    for dir in dirs {
        if !visited_dirs.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if let Some(app) = parse_desktop_file(&path) {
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

fn parse_desktop_file(path: &PathBuf) -> Option<DesktopApp> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut localized_fields: Vec<(String, String)> = Vec::new();
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut is_app = false;
    let mut hidden = false;
    let mut terminal = false;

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
            "Exec" if exec.is_none() => exec = Some(clean_exec(val)),
            "Icon" if icon.is_none() => icon = Some(val.to_string()),
            "NoDisplay" | "Hidden" if val.eq_ignore_ascii_case("true") => hidden = true,
            "Terminal" if val.eq_ignore_ascii_case("true") => terminal = true,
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
    let name = vexel_i18n::pick_desktop_localized(&localized_fields, "Name")?.to_string();
    let raw_exec = exec?;
    if raw_exec.is_empty() {
        return None;
    }

    // Binary name for search aliases: the app's own binary, never the `vexel-term -e`
    // wrapper (otherwise every Terminal=true app, e.g. htop, matches "term" like a terminal).
    let exec_base = raw_exec
        .split_whitespace()
        .next()
        .map(|bin| bin.rsplit('/').next().unwrap_or(bin).to_string());
    let final_exec = if terminal {
        format!("vexel-term -e {raw_exec}")
    } else {
        raw_exec
    };

    let badge = make_badge(&name);
    let comment = vexel_i18n::pick_desktop_localized(&localized_fields, "Comment")
        .map(str::to_string)
        .unwrap_or_else(|| vexel_i18n::t("shell.launch_app_fallback"));
    let desktop_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();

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

fn clean_exec(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|tok| {
            !matches!(
                *tok,
                "%u" | "%U"
                    | "%f"
                    | "%F"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%v"
                    | "%m"
            )
        })
        .map(|tok| tok.trim_matches('"'))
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
        let app = parse_desktop_file(&file).expect("parsed desktop app");
        assert_eq!(app.name, "Taschenrechner");
        assert!(score_desktop_app("Calculator", &app).is_some());
        assert!(score_desktop_app("Taschenrechner", &app).is_some());
        assert!(score_desktop_app("math", &app).is_some());

        let _ = fs::remove_file(&file);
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
        let app = parse_desktop_file(&file).expect("parsed desktop app");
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
