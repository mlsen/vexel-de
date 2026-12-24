//! Batch rename: computes new names for several entries (find/replace, a numbering
//! pattern or a case change), checks them for collisions and applies them in two
//! phases so names may be swapped or shifted within the set.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Replace,
    Pattern,
    Case,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseKind {
    Lower,
    Upper,
    Title,
}

#[derive(Debug, Clone)]
pub struct Rules {
    pub mode: Mode,
    pub find: String,
    pub replace: String,
    pub match_case: bool,
    /// `{name}` stem, `{ext}` extension with dot, `{n}` / `{nn}` / `{nnn}` number.
    pub pattern: String,
    pub start: u64,
    pub case: CaseKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Empty,
    Invalid,
    /// Two entries would get the same name.
    Duplicate,
    /// A file of that name exists and is not part of the rename.
    Exists,
}

/// Splits `name` into stem and extension (with dot); dotfiles keep their name as stem.
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

fn replace_ci(s: &str, find: &str, with: &str) -> String {
    let lower = s.to_lowercase();
    let needle = find.to_lowercase();
    // Lowercasing may change byte lengths; fall back to a plain replace then. Checked
    // per character: "İ" grows and "ẞ" shrinks, so equal totals can still hide shifted
    // offsets (and a slice inside a character).
    let same_len = |t: &str| {
        t.chars()
            .all(|c| c.to_lowercase().map(char::len_utf8).sum::<usize>() == c.len_utf8())
    };
    if !same_len(s) || !same_len(find) {
        return s.replace(find, with);
    }
    let mut out = String::new();
    let mut i = 0;
    while let Some(pos) = lower[i..].find(&needle) {
        out.push_str(&s[i..i + pos]);
        out.push_str(with);
        i += pos + needle.len();
    }
    out.push_str(&s[i..]);
    out
}

fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if start {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        start = c.is_whitespace() || matches!(c, '-' | '_' | '.' | '(' | '[');
    }
    out
}

fn expand_pattern(pattern: &str, stem: &str, ext: &str, n: u64) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let key = &after[..close];
        match key {
            "name" => out.push_str(stem),
            "ext" => out.push_str(ext),
            k if !k.is_empty() && k.chars().all(|c| c == 'n') => {
                out.push_str(&format!("{n:0width$}", width = k.len()))
            }
            _ => {
                out.push('{');
                out.push_str(key);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// New names for `names` (in the given order) under `rules`.
pub fn new_names(names: &[String], rules: &Rules) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let (stem, ext) = split_ext(name);
            match rules.mode {
                Mode::Replace if rules.find.is_empty() => name.clone(),
                Mode::Replace if rules.match_case => name.replace(&rules.find, &rules.replace),
                Mode::Replace => replace_ci(name, &rules.find, &rules.replace),
                Mode::Pattern => expand_pattern(&rules.pattern, stem, ext, rules.start + i as u64),
                Mode::Case => {
                    let stem = match rules.case {
                        CaseKind::Lower => stem.to_lowercase(),
                        CaseKind::Upper => stem.to_uppercase(),
                        CaseKind::Title => title_case(stem),
                    };
                    format!("{stem}{ext}")
                }
            }
        })
        .collect()
}

/// Problems per entry (`None` = fine); `olds` are the current names in `dir`.
pub fn check(dir: &Path, olds: &[String], news: &[String]) -> Vec<Option<Problem>> {
    let mut count: HashMap<String, usize> = HashMap::new();
    for n in news {
        // Case-insensitive file systems (FAT sticks) would collide too.
        *count.entry(n.to_lowercase()).or_default() += 1;
    }
    let olds_set: HashSet<&str> = olds.iter().map(String::as_str).collect();
    olds.iter()
        .zip(news)
        .map(|(old, new)| {
            if new.trim().is_empty() {
                Some(Problem::Empty)
            } else if new.contains('/')
                || new.contains('\0')
                || new == "."
                || new == ".."
                || new.len() > 255
            {
                Some(Problem::Invalid)
            } else if count.get(&new.to_lowercase()).copied().unwrap_or(0) > 1 {
                Some(Problem::Duplicate)
            } else if new != old
                && !olds_set.contains(new.as_str())
                && fs::symlink_metadata(dir.join(new)).is_ok()
                && !same_ignoring_case(old, new)
            {
                Some(Problem::Exists)
            } else {
                None
            }
        })
        .collect()
}

fn same_ignoring_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Renames `pairs` (`from`, `to`) via temporary names, so swaps and shifts work.
/// Nothing is ever overwritten: the final step refuses existing targets. On error
/// every entry goes back to its temporary name first and only then to its old
/// name, so a rollback cannot clobber another entry either.
pub fn apply(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    use crate::fs_ops::rename_noreplace;
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    // (from, tmp, to)
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    for (i, (from, to)) in pairs.iter().enumerate() {
        let dir = from.parent().unwrap_or(Path::new("."));
        let tmp = dir.join(format!(".vexel-rename-{pid}-{nanos}-{i}"));
        if let Err(e) = rename_noreplace(from, &tmp) {
            let stuck = roll_back(&[], &staged);
            return Err(with_stuck(format!("{}: {e}", from.display()), stuck));
        }
        staged.push((from.clone(), tmp, to.clone()));
    }
    for (n, (_, tmp, to)) in staged.iter().enumerate() {
        if let Err(e) = rename_noreplace(tmp, to) {
            let stuck = roll_back(&staged[..n], &staged);
            return Err(with_stuck(format!("{}: {e}", to.display()), stuck));
        }
    }
    Ok(())
}

/// Undoes a partial [`apply`]: entries in `done` (already at `to`) go back to
/// their temporary names, then every staged entry from its temporary name to
/// `from`. Returns the temporary paths that could not be moved back.
fn roll_back(
    done: &[(PathBuf, PathBuf, PathBuf)],
    staged: &[(PathBuf, PathBuf, PathBuf)],
) -> Vec<PathBuf> {
    use crate::fs_ops::rename_noreplace;
    let mut stuck = Vec::new();
    for (_, tmp, to) in done.iter().rev() {
        if rename_noreplace(to, tmp).is_err() {
            stuck.push(to.clone());
        }
    }
    for (from, tmp, _) in staged.iter().rev() {
        if fs::symlink_metadata(tmp).is_ok() && rename_noreplace(tmp, from).is_err() {
            stuck.push(tmp.clone());
        }
    }
    stuck
}

fn with_stuck(msg: String, stuck: Vec<PathBuf>) -> String {
    if stuck.is_empty() {
        return msg;
    }
    let list: Vec<String> = stuck.iter().map(|p| p.display().to_string()).collect();
    vexel_i18n::tf(
        "files.err.rename_stuck",
        &[("error", &msg), ("paths", &list.join(", "))],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(mode: Mode) -> Rules {
        Rules {
            mode,
            find: String::new(),
            replace: String::new(),
            match_case: false,
            pattern: "{name} {nn}{ext}".into(),
            start: 1,
            case: CaseKind::Lower,
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn case_insensitive_replace_with_length_changing_letters() {
        // "İ" grows by a byte when lowercased, "ẞ" shrinks by one: same total length,
        // shifted offsets (this sliced inside "ẞ" and panicked).
        assert_eq!(replace_ci("İaẞ.txt", "a", "b"), "İbẞ.txt");
        assert_eq!(replace_ci("Ärger ÄRGER.txt", "ärger", "x"), "x x.txt");
    }

    #[test]
    fn modes() {
        let n = names(&["IMG_001.JPG", "img_002.jpg", ".bashrc", "README"]);
        let mut r = rules(Mode::Replace);
        r.find = "img_".into();
        r.replace = "Urlaub-".into();
        assert_eq!(
            new_names(&n, &r),
            names(&["Urlaub-001.JPG", "Urlaub-002.jpg", ".bashrc", "README"])
        );
        r.match_case = true;
        assert_eq!(new_names(&n, &r)[0], "IMG_001.JPG");

        let mut r = rules(Mode::Pattern);
        r.pattern = "Foto {nnn}{ext}".into();
        r.start = 9;
        assert_eq!(
            new_names(&n, &r),
            names(&["Foto 009.JPG", "Foto 010.jpg", "Foto 011", "Foto 012"])
        );
        r.pattern = "{x}-{n}".into();
        assert_eq!(new_names(&n, &r)[0], "{x}-9");

        let mut r = rules(Mode::Case);
        r.case = CaseKind::Title;
        assert_eq!(
            new_names(&names(&["mein urlaub-bild.PNG"]), &r),
            names(&["Mein Urlaub-Bild.PNG"])
        );
        r.case = CaseKind::Upper;
        assert_eq!(new_names(&n, &r)[3], "README");
    }

    #[test]
    fn check_and_apply_with_swap() {
        let dir = std::env::temp_dir().join(format!("vexel-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (n, c) in [("a", "A"), ("b", "B"), ("c", "C")] {
            fs::write(dir.join(n), c).unwrap();
        }
        let olds = names(&["a", "b"]);
        assert_eq!(check(&dir, &olds, &names(&["b", "a"])), vec![None, None]);
        assert_eq!(
            check(&dir, &olds, &names(&["c", "x/y"])),
            vec![Some(Problem::Exists), Some(Problem::Invalid)]
        );
        assert_eq!(
            check(&dir, &olds, &names(&["z", "Z"])),
            vec![Some(Problem::Duplicate), Some(Problem::Duplicate)]
        );
        apply(&[
            (dir.join("a"), dir.join("b")),
            (dir.join("b"), dir.join("a")),
        ])
        .unwrap();
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "B");
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "A");
        // A target that exists outside the set rolls everything back.
        assert!(apply(&[
            (dir.join("a"), dir.join("d")),
            (dir.join("b"), dir.join("c"))
        ])
        .is_err());
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "B");
        assert!(!dir.join("d").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_shift_rolls_back_without_losing_files() {
        let dir = std::env::temp_dir().join(format!("vexel-rename-rb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (n, c) in [("a", "A"), ("b", "B"), ("d", "D")] {
            fs::write(dir.join(n), c).unwrap();
        }
        let long = "x".repeat(300);
        let pairs = vec![
            (dir.join("a"), dir.join("b")),
            (dir.join("b"), dir.join("c")),
            (dir.join("d"), dir.join(&long)),
        ];
        assert!(apply(&pairs).is_err());
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "A");
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "B");
        assert_eq!(fs::read_to_string(dir.join("d")).unwrap(), "D");
        assert!(!dir.join("c").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "no temp files left");

        // A target that appears meanwhile is never overwritten.
        fs::write(dir.join("e"), "E").unwrap();
        assert!(apply(&[(dir.join("a"), dir.join("e"))]).is_err());
        assert_eq!(fs::read_to_string(dir.join("e")).unwrap(), "E");
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "A");
        let _ = fs::remove_dir_all(&dir);
    }
}
