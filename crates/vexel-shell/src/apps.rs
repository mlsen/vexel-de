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
            || (!a.desktop_id.is_empty() && q.ends_with(&format!(".{}", a.desktop_id.to_ascii_lowercase())))
    })
}

/// Scans standard XDG & NixOS `.desktop` directories once on startup.
pub fn scan_desktop_apps() -> Vec<DesktopApp> {
    let mut apps = vec![
        DesktopApp {
            name: vexel_i18n::t("shell.apps.term_name"),
            comment: vexel_i18n::t("shell.apps.term_comment"),
            exec: "vexel-term".to_string(),
            badge: ">_".to_string(),
            icon: "utilities-terminal".to_string(),
            desktop_id: "vexel-term".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.files_name"),
            comment: vexel_i18n::t("shell.apps.files_comment"),
            exec: "vexel-files".to_string(),
            badge: "FS".to_string(),
            icon: "system-file-manager".to_string(),
            desktop_id: "vexel-files".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.view_name"),
            comment: vexel_i18n::t("shell.apps.view_comment"),
            exec: "vexel-view".to_string(),
            badge: "IM".to_string(),
            icon: "image-x-generic".to_string(),
            desktop_id: "vexel-view".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.taskmgr_name"),
            comment: vexel_i18n::t("shell.apps.taskmgr_comment"),
            exec: "vexel-taskmgr".to_string(),
            badge: "TM".to_string(),
            icon: "utilities-system-monitor".to_string(),
            desktop_id: "vexel-taskmgr".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.settings_name"),
            comment: vexel_i18n::t("shell.apps.settings_comment"),
            exec: "vexel-settings".to_string(),
            badge: "ST".to_string(),
            icon: "preferences-system".to_string(),
            desktop_id: "vexel-settings".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.shot_name"),
            comment: vexel_i18n::t("shell.apps.shot_comment"),
            exec: "vexel-shot".to_string(),
            badge: "SS".to_string(),
            icon: "applets-screenshooter".to_string(),
            desktop_id: "vexel-shot".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.clip_name"),
            comment: vexel_i18n::t("shell.apps.clip_comment"),
            exec: "vexel-clip".to_string(),
            badge: "CB".to_string(),
            icon: "edit-paste".to_string(),
            desktop_id: "vexel-clip".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.edit_name"),
            comment: vexel_i18n::t("shell.apps.edit_comment"),
            exec: "vexel-edit".to_string(),
            badge: "ED".to_string(),
            icon: "accessories-text-editor".to_string(),
            desktop_id: "vexel-edit".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.store_name"),
            comment: vexel_i18n::t("shell.apps.store_comment"),
            exec: "vexel-store".to_string(),
            badge: "ST".to_string(),
            icon: "system-software-install".to_string(),
            desktop_id: "vexel-store".to_string(),
        },
        DesktopApp {
            name: vexel_i18n::t("shell.apps.foot_name"),
            comment: vexel_i18n::t("shell.apps.foot_comment"),
            exec: "foot -f monospace:size=11".to_string(),
            badge: "FT".to_string(),
            icon: "foot".to_string(),
            desktop_id: "foot".to_string(),
        },
    ];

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
    if apps.len() > 10 {
        apps[10..].sort_by_key(|a| a.name.to_ascii_lowercase());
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
            k if k == "Name" || k.starts_with("Name[") || k == "Comment" || k.starts_with("Comment[") => {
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

    let final_exec = if terminal {
        format!("foot -f monospace:size=11 -e {raw_exec}")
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

    Some(DesktopApp {
        name,
        comment,
        exec: final_exec,
        badge,
        icon: icon.unwrap_or_default(),
        desktop_id,
    })
}

fn clean_exec(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|tok| !matches!(*tok, "%u" | "%U" | "%f" | "%F" | "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m"))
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

/// Simple fuzzy score (higher = better match, None = no match).
pub fn fuzzy_score(query: &str, haystack: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let h = haystack.to_ascii_lowercase();
    if h == q {
        return Some(1000);
    }
    if h.starts_with(&q) {
        return Some(700 - h.len() as i32);
    }
    if let Some(pos) = h.find(&q) {
        return Some(500 - pos as i32 * 2);
    }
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
