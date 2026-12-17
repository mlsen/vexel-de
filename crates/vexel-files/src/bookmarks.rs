//! Folder bookmarks shared with GTK file choosers and other file managers
//! (`$XDG_CONFIG_HOME/gtk-3.0/bookmarks`: one `URI [label]` per line).
//! Lines this module does not understand (e.g. `sftp://` URIs) are kept as they are.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub path: PathBuf,
    /// Custom label; `None` shows the folder name.
    pub label: Option<String>,
}

impl Bookmark {
    pub fn display_name(&self) -> String {
        self.label.clone().unwrap_or_else(|| {
            self.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.display().to_string())
        })
    }
}

pub fn file_path() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::fs_ops::home_dir().join(".config"))
        .join("gtk-3.0/bookmarks")
}

fn parse_line(line: &str) -> Option<Bookmark> {
    let line = line.trim();
    let (uri, label) = match line.split_once(' ') {
        Some((u, l)) => (u, Some(l.trim().to_string()).filter(|l| !l.is_empty())),
        None => (line, None),
    };
    let path = crate::dnd::decode_uri(uri)?;
    Some(Bookmark { path, label })
}

pub fn parse(content: &str) -> Vec<Bookmark> {
    content.lines().filter_map(parse_line).collect()
}

pub fn load() -> Vec<Bookmark> {
    fs::read_to_string(file_path())
        .map(|c| parse(&c))
        .unwrap_or_default()
}

fn line_for(b: &Bookmark) -> String {
    let uri = crate::mime::file_uri(&b.path);
    match &b.label {
        Some(l) => format!("{uri} {l}"),
        None => uri,
    }
}

/// Rewrites `content` with `list` as its file bookmarks, keeping foreign lines in
/// place (file lines are replaced in order, extra ones appended).
pub fn render(content: &str, list: &[Bookmark]) -> String {
    let mut out = Vec::new();
    let mut it = list.iter();
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if parse_line(line).is_some() {
            if let Some(b) = it.next() {
                out.push(line_for(b));
            }
        } else {
            out.push(line.to_string());
        }
    }
    out.extend(it.map(line_for));
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

pub fn save(list: &[Bookmark]) -> std::io::Result<()> {
    let path = file_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Only a missing file counts as empty; any other read error must not lead to
    // the file being replaced by our list alone.
    let old = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let tmp = path.with_extension(format!("vexel-tmp-{}", std::process::id()));
    fs::write(&tmp, render(&old, list))?;
    fs::rename(tmp, path)
}

/// Adds `dir` unless it is already bookmarked. Returns whether it was added.
pub fn add(dir: &Path) -> std::io::Result<bool> {
    let mut list = load();
    if list.iter().any(|b| b.path == dir) {
        return Ok(false);
    }
    list.push(Bookmark {
        path: dir.to_path_buf(),
        label: None,
    });
    save(&list).map(|_| true)
}

pub fn remove(dir: &Path) -> std::io::Result<()> {
    let mut list = load();
    list.retain(|b| b.path != dir);
    save(&list)
}

pub fn rename(dir: &Path, label: &str) -> std::io::Result<()> {
    let mut list = load();
    for b in list.iter_mut().filter(|b| b.path == dir) {
        let default = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        b.label = Some(label.trim().to_string()).filter(|l| !l.is_empty() && *l != default);
    }
    save(&list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_render_keep_foreign_lines() {
        let content = "file:///home/u/Code%20Base\nsftp://host/srv Server\nfile:///tmp Temp\n\n";
        let list = parse(content);
        assert_eq!(
            list,
            vec![
                Bookmark {
                    path: PathBuf::from("/home/u/Code Base"),
                    label: None
                },
                Bookmark {
                    path: PathBuf::from("/tmp"),
                    label: Some("Temp".into())
                },
            ]
        );
        assert_eq!(list[0].display_name(), "Code Base");

        // Remove the first, add one: the sftp line stays where it was.
        let next = vec![
            list[1].clone(),
            Bookmark {
                path: PathBuf::from("/srv/ü"),
                label: None,
            },
        ];
        assert_eq!(
            render(content, &next),
            "file:///tmp Temp\nsftp://host/srv Server\nfile:///srv/%C3%BC\n"
        );
    }
}
