//! Content search ("find in files") with ripgrep, or grep where rg is missing.
//! Each hit carries the first matching line, shown as the entry's note.

use std::io::{BufRead, BufReader};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: PathBuf,
    pub line: u64,
    pub text: String,
}

/// Directories nobody wants in content search results.
const SKIP_DIRS: [&str; 4] = [".git", "node_modules", "target", ".cache"];

fn command(root: &Path, query: &str, show_hidden: bool) -> Option<Command> {
    // Smart case: case-sensitive only if the query has capitals.
    let ignore_case = !query.chars().any(char::is_uppercase);
    if let Some(rg) = crate::mime::find_program("rg") {
        let mut c = Command::new(rg);
        c.args([
            "--null",
            "--line-number",
            "--no-heading",
            "--color=never",
            "--max-count=1",
            "--fixed-strings",
            "--max-columns=240",
            "--max-columns-preview",
            "--max-filesize=64M",
        ]);
        if ignore_case {
            c.arg("--ignore-case");
        }
        if show_hidden {
            c.arg("--hidden");
        }
        for d in SKIP_DIRS {
            c.arg("--glob").arg(format!("!{d}"));
        }
        c.arg("--").arg(query).arg(root);
        return Some(c);
    }
    let grep = crate::mime::find_program("grep")?;
    let mut c = Command::new(grep);
    c.args(["-r", "-I", "-n", "-Z", "-F", "-m1", "--color=never"]);
    if ignore_case {
        c.arg("-i");
    }
    for d in SKIP_DIRS {
        c.arg(format!("--exclude-dir={d}"));
    }
    c.arg("--").arg(query).arg(root);
    Some(c)
}

/// Parses one output line: `path\0line:text`.
fn parse_line(raw: &[u8]) -> Option<Hit> {
    let nul = raw.iter().position(|&b| b == 0)?;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(&raw[..nul]));
    let rest = String::from_utf8_lossy(&raw[nul + 1..]);
    let (line, text) = rest.split_once(':')?;
    Some(Hit {
        path,
        line: line.trim().parse().ok()?,
        text: text.trim().chars().take(200).collect(),
    })
}

fn hidden_below(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root)
        .map(|rel| {
            rel.components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        })
        .unwrap_or(false)
}

/// Searches file contents below `root`; stops at `max` hits or when `cancel` is set.
pub fn content_search(
    root: &Path,
    query: &str,
    show_hidden: bool,
    max: usize,
    cancel: &Arc<AtomicBool>,
) -> Vec<Hit> {
    let Some(mut cmd) = command(root, query, show_hidden) else {
        return Vec::new();
    };
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    // Kill the search when it is cancelled, even while no output arrives.
    let pid = child.id() as libc::pid_t;
    let done = Arc::new(AtomicBool::new(false));
    {
        let (cancel, done) = (cancel.clone(), done.clone());
        let _ = std::thread::Builder::new()
            .name("vexel-search-watch".into())
            .spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    if cancel.load(Ordering::Relaxed) {
                        unsafe { libc::kill(pid, libc::SIGTERM) };
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
    }
    let mut hits = Vec::new();
    if let Some(out) = child.stdout.take() {
        let mut reader = BufReader::new(out);
        let mut buf = Vec::new();
        while reader.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
            if let Some(hit) = parse_line(buf.strip_suffix(b"\n").unwrap_or(&buf)) {
                if show_hidden || !hidden_below(root, &hit.path) {
                    hits.push(hit);
                }
            }
            buf.clear();
            if hits.len() >= max || cancel.load(Ordering::Relaxed) {
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    done.store(true, Ordering::Relaxed);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_output_lines() {
        assert_eq!(
            parse_line(b"/a/b c.txt\x0012:  hello: world "),
            Some(Hit {
                path: PathBuf::from("/a/b c.txt"),
                line: 12,
                text: "hello: world".into()
            })
        );
        assert_eq!(parse_line(b"no nul here"), None);
    }

    #[test]
    fn finds_content() {
        if crate::mime::find_program("rg").is_none() && crate::mime::find_program("grep").is_none()
        {
            return;
        }
        let dir = std::env::temp_dir().join(format!("vexel-search-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();
        fs::write(dir.join("a.txt"), "eins\nzwei Nadel drei\n").unwrap();
        fs::write(dir.join("sub/b.md"), "keine\n").unwrap();
        fs::write(dir.join(".hidden/c.txt"), "nadel\n").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let hits = content_search(&dir, "nadel", false, 10, &cancel);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].path, dir.join("a.txt"));
        assert_eq!(hits[0].line, 2);
        assert_eq!(content_search(&dir, "nadel", true, 10, &cancel).len(), 2);
        // Capitals make it case-sensitive.
        assert_eq!(content_search(&dir, "NADEL", true, 10, &cancel).len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
