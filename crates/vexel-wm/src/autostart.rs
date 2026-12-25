use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Parsed executable invocation from a Freedesktop XDG autostart `.desktop` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    pub desktop_file: String,
    pub program: String,
    pub args: Vec<String>,
}

/// Returns true if the executable name or absolute path exists on the system.
fn command_exists(program: &str) -> bool {
    let p = Path::new(program);
    if p.is_absolute() || program.contains('/') {
        return p.is_file();
    }
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path_var).any(|dir| dir.join(program).is_file())
}

/// Splits a Desktop Entry `Exec=` line into `(program, args)`, respecting single/double quotes
/// and stripping Freedesktop field codes (`%u`, `%U`, `%f`, `%F`, `%i`, `%c`, `%k`, etc.).
pub fn parse_desktop_exec(exec_line: &str) -> Option<(String, Vec<String>)> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in exec_line.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escape = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    let mut cleaned: Vec<String> = Vec::with_capacity(tokens.len());
    for tok in tokens {
        // Freedesktop field codes: %f %F %u %U %d %D %n %N %i %c %k %v %m
        if tok.len() == 2 && tok.starts_with('%') {
            if tok == "%%" {
                cleaned.push("%".to_string());
            }
            continue;
        }
        let unescaped = tok.replace("%%", "%");
        if !unescaped.is_empty() {
            cleaned.push(unescaped);
        }
    }

    let mut iter = cleaned.into_iter();
    let program = iter.next()?;
    let args: Vec<String> = iter.collect();
    Some((program, args))
}

/// Checks whether an autostart `.desktop` filename is managed directly by VEXEL / systemd
/// (e.g. polkit agents, gnome-keyring, xdg-user-dirs) and should not be double-launched.
fn is_managed_by_vexel(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.starts_with("gnome-keyring-")
        || lower.starts_with("polkit-")
        || lower.contains("polkit-gnome")
        || lower.contains("polkit-kde")
        || lower.starts_with("xdg-user-dirs")
        || lower.starts_with("vexel-")
}

/// Parses a single `.desktop` file string under Freedesktop Autostart rules for `XDG_CURRENT_DESKTOP=VEXEL`.
/// Returns `Ok(Some(entry))` if runnable, `Ok(None)` if disabled/filtered out.
pub fn parse_autostart_desktop(file_name: &str, content: &str) -> Option<AutostartEntry> {
    if is_managed_by_vexel(file_name) {
        return None;
    }

    let mut in_main = false;
    let mut entry_type: Option<&str> = None;
    let mut exec_raw: Option<&str> = None;
    let mut try_exec: Option<&str> = None;
    let mut hidden = false;
    let mut gnome_enabled = true;
    let mut only_show_in: Option<&str> = None;
    let mut not_show_in: Option<&str> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val),
            "Exec" => exec_raw = Some(val),
            "TryExec" => try_exec = Some(val),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" => gnome_enabled = !val.eq_ignore_ascii_case("false"),
            "OnlyShowIn" => only_show_in = Some(val),
            "NotShowIn" => not_show_in = Some(val),
            _ => {}
        }
    }

    if hidden || !gnome_enabled {
        return None;
    }
    if let Some(ty) = entry_type {
        if !ty.eq_ignore_ascii_case("Application") {
            return None;
        }
    }
    if let Some(only) = only_show_in {
        let matches = only
            .split(';')
            .map(str::trim)
            .any(|d| d.eq_ignore_ascii_case("VEXEL"));
        if !matches {
            return None;
        }
    }
    if let Some(not_in) = not_show_in {
        let excluded = not_in
            .split(';')
            .map(str::trim)
            .any(|d| d.eq_ignore_ascii_case("VEXEL"));
        if excluded {
            return None;
        }
    }
    if let Some(te) = try_exec.filter(|s| !s.is_empty()) {
        if !command_exists(te) {
            return None;
        }
    }

    let (program, args) = parse_desktop_exec(exec_raw?)?;
    Some(AutostartEntry {
        desktop_file: file_name.to_string(),
        program,
        args,
    })
}

/// Returns XDG autostart directories in Freedesktop priority order (user overrides system).
pub fn xdg_autostart_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg_cfg) = env::var("XDG_CONFIG_HOME") {
        if !xdg_cfg.trim().is_empty() {
            dirs.push(PathBuf::from(xdg_cfg.trim()).join("autostart"));
        }
    } else if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            dirs.push(PathBuf::from(home.trim()).join(".config/autostart"));
        }
    }

    if let Ok(cfg_dirs) = env::var("XDG_CONFIG_DIRS") {
        for part in cfg_dirs.split(':').filter(|s| !s.trim().is_empty()) {
            dirs.push(PathBuf::from(part.trim()).join("autostart"));
        }
    } else {
        dirs.push(PathBuf::from("/etc/xdg/autostart"));
    }

    dirs.push(PathBuf::from("/run/current-system/sw/etc/xdg/autostart"));

    let mut dedup = Vec::new();
    for d in dirs {
        if !dedup.contains(&d) {
            dedup.push(d);
        }
    }
    dedup
}

/// Discovers runnable XDG autostart entries from `dirs`, deduplicating by `.desktop` filename
/// so user entries in `~/.config/autostart` override or disable (`Hidden=true`) system entries.
pub fn discover_xdg_autostart_in_dirs(dirs: &[PathBuf]) -> Vec<AutostartEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|ent| ent.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("desktop"))
            .collect();
        paths.sort();

        for path in paths {
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // First directory wins per XDG Autostart spec (even if Hidden=true!)
            if !seen.insert(file_name.to_string()) {
                continue;
            }
            let Ok(content) = vexel_protocol::sys::files::read_desktop_entry(&path) else {
                continue;
            };
            if let Some(entry) = parse_autostart_desktop(file_name, &content) {
                out.push(entry);
            }
        }
    }

    out
}

pub fn discover_xdg_autostart() -> Vec<AutostartEntry> {
    discover_xdg_autostart_in_dirs(&xdg_autostart_dirs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_exec_with_quotes_and_field_codes() {
        let (prog, args) = parse_desktop_exec(r#""/usr/bin/my app" --flag "hello world" %U %%foo"#)
            .expect("parsed");
        assert_eq!(prog, "/usr/bin/my app");
        assert_eq!(args, vec!["--flag", "hello world", "%foo"]);
    }

    #[test]
    fn respects_hidden_only_show_in_not_show_in_and_dedup() {
        let base =
            std::env::temp_dir().join(format!("vexel-autostart-test-{}", std::process::id()));
        let user_dir = base.join("user");
        let sys_dir = base.join("sys");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&user_dir).unwrap();
        fs::create_dir_all(&sys_dir).unwrap();

        // System has nm-applet, gnome-only, and hidden-by-user
        fs::write(
            sys_dir.join("nm-applet.desktop"),
            "[Desktop Entry]\nType=Application\nName=NM\nExec=nm-applet --indicator\n",
        )
        .unwrap();
        fs::write(
            sys_dir.join("gnome-only.desktop"),
            "[Desktop Entry]\nType=Application\nExec=gnome-foo\nOnlyShowIn=GNOME;\n",
        )
        .unwrap();
        fs::write(
            sys_dir.join("disabled.desktop"),
            "[Desktop Entry]\nType=Application\nExec=should-not-run\n",
        )
        .unwrap();
        fs::write(
            sys_dir.join("not-vexel.desktop"),
            "[Desktop Entry]\nType=Application\nExec=skip-me\nNotShowIn=KDE;VEXEL;\n",
        )
        .unwrap();
        // User disables disabled.desktop with Hidden=true
        fs::write(
            user_dir.join("disabled.desktop"),
            "[Desktop Entry]\nType=Application\nHidden=true\nExec=should-not-run\n",
        )
        .unwrap();
        // User adds a VEXEL-specific entry
        fs::write(
            user_dir.join("nextcloud.desktop"),
            "[Desktop Entry]\nType=Application\nExec=nextcloud --background %u\nOnlyShowIn=VEXEL;GNOME;\n",
        )
        .unwrap();

        let entries = discover_xdg_autostart_in_dirs(&[user_dir, sys_dir]);
        let names: Vec<&str> = entries.iter().map(|e| e.desktop_file.as_str()).collect();
        assert_eq!(names, vec!["nextcloud.desktop", "nm-applet.desktop"]);
        assert_eq!(entries[0].program, "nextcloud");
        assert_eq!(entries[0].args, vec!["--background"]);
        assert_eq!(entries[1].program, "nm-applet");
        assert_eq!(entries[1].args, vec!["--indicator"]);

        let _ = fs::remove_dir_all(&base);
    }
}
