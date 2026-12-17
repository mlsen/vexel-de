//! Git status badges: which entries of a folder inside a work tree are
//! modified, new, untracked, ignored, ...
//!
//! `git status` runs on a background thread per listing (with a timeout);
//! the pane keeps showing the previous result for the same folder until the
//! new one is in, so a refresh does not make the badges flicker.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Status of one entry, ordered by how much it matters (a folder shows the
/// strongest mark of what is inside).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    Ignored,
    Untracked,
    Renamed,
    Added,
    Modified,
    Deleted,
    Conflict,
}

impl Mark {
    pub fn letter(self) -> &'static str {
        match self {
            Mark::Ignored => "I",
            Mark::Untracked => "?",
            Mark::Renamed => "R",
            Mark::Added => "A",
            Mark::Modified => "M",
            Mark::Deleted => "D",
            Mark::Conflict => "!",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GitView {
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    /// Entry name (in the listed folder) → mark.
    pub marks: HashMap<String, Mark>,
    /// The listed folder itself is untracked or ignored: applies to everything in it.
    pub all: Option<Mark>,
}

impl GitView {
    pub fn mark(&self, name: &str) -> Option<Mark> {
        self.marks.get(name).copied().or(self.all)
    }

    /// "main ↑1 ↓2"
    pub fn branch_label(&self) -> String {
        let mut s = self.branch.clone();
        if self.ahead > 0 {
            s.push_str(&format!(" ↑{}", self.ahead));
        }
        if self.behind > 0 {
            s.push_str(&format!(" ↓{}", self.behind));
        }
        s
    }
}

/// The work tree `dir` belongs to (walks up looking for `.git`).
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    if !dir.is_absolute() {
        return None;
    }
    dir.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// `.git` is a folder in a normal clone; in linked worktrees and submodules
/// it is a file `gitdir: <path>` (relative paths count from the work tree).
pub fn resolve_git_dir(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(dot_git.to_path_buf());
    }
    let text = std::fs::read_to_string(dot_git).ok()?;
    let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let path = dot_git.parent()?.join(target);
    path.is_dir().then_some(path)
}

fn git_available() -> bool {
    static HAVE: OnceLock<bool> = OnceLock::new();
    *HAVE.get_or_init(|| crate::mime::find_program("git").is_some())
}

/// A running (or finished) `git status` for one folder.
pub struct GitJob {
    pub dir: PathBuf,
    /// The work tree's git folder, where its index and HEAD live (watched so
    /// `git add` / `commit` in a terminal update the badges).
    pub git_dir: Option<PathBuf>,
    result: Arc<OnceLock<Option<GitView>>>,
    /// Shown until `result` is in (previous result for the same folder).
    fallback: Option<GitView>,
    announced: AtomicBool,
}

impl GitJob {
    /// Starts `git status` for `dir` when it is inside a work tree.
    pub fn start(dir: &Path, prev: Option<&Arc<GitJob>>) -> Option<Arc<GitJob>> {
        if !git_available() {
            return None;
        }
        let root = repo_root(dir)?;
        let prefix = dir.strip_prefix(&root).ok()?.to_path_buf();
        let fallback = prev
            .filter(|p| p.dir == dir)
            .and_then(|p| p.view().cloned());
        let result = Arc::new(OnceLock::new());
        let cell = result.clone();
        let run_dir = dir.to_path_buf();
        std::thread::spawn(move || {
            let view = run_status(&run_dir).map(|out| parse(&out, &prefix));
            let _ = cell.set(view);
            crate::waker::wake();
        });
        let git_dir = resolve_git_dir(&root.join(".git"));
        Some(Arc::new(GitJob {
            dir: dir.to_path_buf(),
            git_dir,
            result,
            fallback,
            announced: AtomicBool::new(false),
        }))
    }

    pub fn view(&self) -> Option<&GitView> {
        match self.result.get() {
            Some(v) => v.as_ref(),
            None => self.fallback.as_ref(),
        }
    }

    /// True once, when the result has just come in (to trigger a redraw).
    pub fn take_ready(&self) -> bool {
        self.result.get().is_some() && !self.announced.swap(true, Ordering::Relaxed)
    }
}

/// Config overrides (key, value) that keep `git status` from running anything a
/// repository's own config asks for. The badges run for every folder the user
/// merely opens, including repos from archives or USB sticks: `core.fsmonitor` and
/// the `filter.<name>.clean/process` drivers in `.git/config` would otherwise run
/// arbitrary commands. Drivers only in the user's own config (e.g. git-lfs) stay.
/// Applied with [`apply_overrides`] (environment, not `-c`: a filter name may
/// contain `=`, which `-c` would split at).
fn untrusted_config_overrides(dir: &Path) -> Vec<(String, String)> {
    let mut args = vec![("core.fsmonitor".to_string(), "false".to_string())];
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "--show-scope", "-z", "--get-regexp", r"^filter\."])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return args;
    };
    let mut names: Vec<String> = Vec::new();
    for name in repo_filter_names(&out.stdout) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    for name in names {
        for var in ["clean", "smudge", "process"] {
            args.push((format!("filter.{name}.{var}"), String::new()));
        }
        args.push((format!("filter.{name}.required"), "false".into()));
    }
    args
}

/// Passes `overrides` as `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n`
/// (command-line precedence, keys taken verbatim).
fn apply_overrides(cmd: &mut Command, overrides: &[(String, String)]) {
    cmd.env("GIT_CONFIG_COUNT", overrides.len().to_string());
    for (i, (k, v)) in overrides.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{i}"), k);
        cmd.env(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
}

/// Filter driver names defined by the repository itself, from
/// `git config --show-scope -z --get-regexp ^filter\.`: NUL-separated pairs of
/// `scope` and `key\nvalue`. A repository entry identical to one in the user's or
/// system config (`git lfs install --local` writes the same commands as the global
/// install) is trusted and keeps working.
fn repo_filter_names(out: &[u8]) -> Vec<String> {
    let mut entries: Vec<(&[u8], String, String)> = Vec::new();
    let mut recs = out.split(|&b| b == 0);
    while let (Some(scope), Some(entry)) = (recs.next(), recs.next()) {
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = entry.split_once('\n').unwrap_or((&entry, ""));
        entries.push((scope, key.to_string(), value.to_string()));
    }
    let trusted = |key: &str, value: &str| {
        entries
            .iter()
            .any(|(scope, k, v)| matches!(*scope, b"global" | b"system") && k == key && v == value)
    };
    let mut names = Vec::new();
    for (scope, key, value) in &entries {
        if !matches!(*scope, b"local" | b"worktree") || trusted(key, value) {
            continue;
        }
        if let Some((name, _var)) = key.strip_prefix("filter.").and_then(|k| k.rsplit_once('.')) {
            names.push(name.to_string());
        }
    }
    names
}

fn run_status(dir: &Path) -> Option<Vec<u8>> {
    let mut cmd = Command::new("git");
    apply_overrides(&mut cmd, &untrusted_config_overrides(dir));
    let mut child = cmd
        .arg("-C")
        .arg(dir)
        .args([
            "--no-optional-locks",
            "status",
            "--ignore-submodules=all",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--untracked-files=normal",
            "--ignored=matching",
            "--",
            ".",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn mark_for(xy: &[u8]) -> Option<Mark> {
    let (x, y) = (*xy.first()?, *xy.get(1)?);
    Some(match (x, y) {
        (b'?', b'?') => Mark::Untracked,
        (b'!', b'!') => Mark::Ignored,
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Mark::Conflict,
        (b'R' | b'C', _) | (_, b'R' | b'C') => Mark::Renamed,
        (_, b'D') | (b'D', _) => Mark::Deleted,
        (b'A', _) => Mark::Added,
        _ => Mark::Modified,
    })
}

/// Parses `git status --porcelain=v1 -z --branch` output. Paths are relative
/// to the work tree root; `prefix` is the listed folder relative to it.
pub fn parse(out: &[u8], prefix: &Path) -> GitView {
    let mut view = GitView::default();
    let mut prefix = prefix.to_string_lossy().into_owned();
    if !prefix.is_empty() && !prefix.ends_with('/') {
        prefix.push('/');
    }
    let mut records = out.split(|&b| b == 0).filter(|r| !r.is_empty());
    while let Some(rec) = records.next() {
        if let Some(head) = rec.strip_prefix(b"## ") {
            parse_branch(&String::from_utf8_lossy(head), &mut view);
            continue;
        }
        if rec.len() < 4 {
            continue;
        }
        let Some(mark) = mark_for(&rec[..2]) else {
            continue;
        };
        if matches!(rec[0], b'R' | b'C') || matches!(rec[1], b'R' | b'C') {
            // The original path follows as its own record.
            records.next();
        }
        let path = String::from_utf8_lossy(&rec[3..]);
        let Some(rest) = path.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let rest = rest.trim_end_matches('/');
        if rest.is_empty() {
            // The listed folder itself shows up as "dir/" when untracked or ignored.
            if matches!(mark, Mark::Untracked | Mark::Ignored) {
                view.all = Some(mark);
            }
            continue;
        }
        let (name, nested) = match rest.split_once('/') {
            Some((first, _)) => (first, true),
            None => (rest, false),
        };
        let mark = match mark {
            // A folder with ignored files in it is not ignored itself.
            Mark::Ignored if nested => continue,
            Mark::Deleted | Mark::Renamed if nested => Mark::Modified,
            m => m,
        };
        let slot = view.marks.entry(name.to_string()).or_insert(mark);
        if mark > *slot {
            *slot = mark;
        }
    }
    view
}

fn parse_branch(head: &str, view: &mut GitView) {
    let (name_part, tracking) = match head.split_once(" [") {
        Some((n, t)) => (n, Some(t.trim_end_matches(']'))),
        None => (head, None),
    };
    let name = if let Some(n) = name_part.strip_prefix("No commits yet on ") {
        n
    } else if let Some(n) = name_part.strip_prefix("Initial commit on ") {
        n
    } else {
        name_part.split("...").next().unwrap_or(name_part)
    };
    view.branch = if name == "HEAD (no branch)" {
        "HEAD".into()
    } else {
        name.to_string()
    };
    for part in tracking.into_iter().flat_map(|t| t.split(", ")) {
        if let Some(n) = part.strip_prefix("ahead ") {
            view.ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            view.behind = n.parse().unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(records: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        for r in records {
            v.extend_from_slice(r.as_bytes());
            v.push(0);
        }
        v
    }

    #[test]
    fn marks_entries_of_the_listed_folder() {
        let o = out(&[
            "## main...origin/main [ahead 2, behind 1]",
            " M src/main.rs",
            "A  src/new.rs",
            "?? src/scratch/",
            "!! src/target/",
            "?? README.md",
            " M src/ui/view.rs",
            "?? src/ui/tmp.txt",
            "!! src/ui/cache/",
            "R  src/b.rs",
            "src/a.rs",
            "UU src/c.rs",
        ]);
        let v = parse(&o, Path::new("src"));
        assert_eq!(v.branch, "main");
        assert_eq!((v.ahead, v.behind), (2, 1));
        assert_eq!(v.branch_label(), "main ↑2 ↓1");
        assert_eq!(v.mark("main.rs"), Some(Mark::Modified));
        assert_eq!(v.mark("new.rs"), Some(Mark::Added));
        assert_eq!(v.mark("scratch"), Some(Mark::Untracked));
        assert_eq!(v.mark("target"), Some(Mark::Ignored));
        // Strongest mark inside a folder; ignored content does not count.
        assert_eq!(v.mark("ui"), Some(Mark::Modified));
        assert_eq!(v.mark("b.rs"), Some(Mark::Renamed));
        assert_eq!(v.mark("a.rs"), None, "rename source is skipped");
        assert_eq!(v.mark("c.rs"), Some(Mark::Conflict));
        assert_eq!(v.mark("README.md"), None, "outside the folder");
        assert_eq!(v.all, None);
    }

    #[test]
    fn root_folder_and_whole_untracked_folder() {
        let o = out(&["## No commits yet on dev", "?? a.txt", "?? sub/"]);
        let v = parse(&o, Path::new(""));
        assert_eq!(v.branch, "dev");
        assert_eq!(v.mark("a.txt"), Some(Mark::Untracked));
        assert_eq!(v.mark("sub"), Some(Mark::Untracked));

        let o = out(&["## HEAD (no branch)", "?? sub/"]);
        let v = parse(&o, Path::new("sub"));
        assert_eq!(v.branch, "HEAD");
        assert_eq!(v.all, Some(Mark::Untracked));
        assert_eq!(v.mark("anything"), Some(Mark::Untracked));
    }

    #[test]
    fn repo_filter_names_only_from_repo_scopes() {
        let out = b"global\0filter.lfs.clean\ngit-lfs clean -- %f\0local\0filter.evil.clean\ntouch x\0worktree\0filter.a.b.process\ny\0local\0core.bare\nfalse\0";
        assert_eq!(repo_filter_names(out), vec!["evil", "a.b"]);
        // Same command as the user's global git-lfs: trusted. Different: not.
        let lfs = b"global\0filter.lfs.clean\ngit-lfs clean -- %f\0local\0filter.lfs.clean\ngit-lfs clean -- %f\0local\0filter.lfs.smudge\nsh evil\0";
        assert_eq!(repo_filter_names(lfs), vec!["lfs"]);
        let same = b"global\0filter.lfs.clean\ngit-lfs clean -- %f\0local\0filter.lfs.clean\ngit-lfs clean -- %f\0";
        assert!(repo_filter_names(same).is_empty());
    }

    #[test]
    fn worktree_rename_records_are_paired() {
        let o = out(&["## main", " R new.txt", "ab_old.txt", " M x.txt"]);
        let v = parse(&o, Path::new(""));
        assert_eq!(v.mark("new.txt"), Some(Mark::Renamed));
        assert_eq!(v.mark("old.txt"), None);
        assert_eq!(v.mark("x.txt"), Some(Mark::Modified));
    }

    #[test]
    fn status_does_not_run_repo_commands() {
        let tmp = std::env::temp_dir().join(format!("vexel-git-evil-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&tmp)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        if !git_available() || !git(&["init", "-q"]) {
            let _ = std::fs::remove_dir_all(&tmp);
            return;
        }
        std::fs::write(tmp.join("a.txt"), "a").unwrap();
        // A second driver whose name contains '=' (`-c filter.x=y.clean=` would be
        // read as key `filter.x`).
        std::fs::write(tmp.join("b.md"), "a").unwrap();
        std::fs::write(
            tmp.join(".gitattributes"),
            "*.txt filter=evil\n*.md filter=x=y\n",
        )
        .unwrap();
        assert!(git(&["add", "-A"]) && git(&["commit", "-qm", "x"]));
        let m1 = tmp.join("fsmonitor-ran");
        let m2 = tmp.join("filter-ran");
        assert!(git(&[
            "config",
            "core.fsmonitor",
            &format!("touch '{}'; false", m1.display())
        ]));
        assert!(git(&[
            "config",
            "filter.evil.clean",
            &format!("touch '{}'; cat", m2.display())
        ]));
        let m3 = tmp.join("eq-filter-ran");
        assert!(git(&[
            "config",
            "filter.x=y.clean",
            &format!("touch '{}'; cat", m3.display())
        ]));
        // Stat data no longer matches the index, as right after unpacking an archive.
        std::fs::write(tmp.join("a.txt"), "b").unwrap();
        std::fs::write(tmp.join("b.md"), "b").unwrap();
        let out = run_status(&tmp).expect("git status runs");
        assert!(!m1.exists(), "core.fsmonitor ran");
        assert!(!m2.exists(), "filter driver ran");
        assert!(!m3.exists(), "filter driver with '=' in its name ran");
        assert_eq!(
            parse(&out, Path::new("")).mark("a.txt"),
            Some(Mark::Modified)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolves_gitdir_files() {
        let tmp = std::env::temp_dir().join(format!("vexel-gitdir-{}", std::process::id()));
        let wt = tmp.join("wt");
        let real = tmp.join("main/.git/worktrees/wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();
        assert_eq!(
            resolve_git_dir(&wt.join(".git")),
            Some(wt.join("../main/.git/worktrees/wt"))
        );
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", real.display())).unwrap();
        assert_eq!(resolve_git_dir(&wt.join(".git")), Some(real.clone()));
        std::fs::write(wt.join(".git"), "gitdir: /does/not/exist\n").unwrap();
        assert_eq!(resolve_git_dir(&wt.join(".git")), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn finds_repo_root_and_runs_git() {
        let tmp = std::env::temp_dir().join(format!("vexel-git-{}", std::process::id()));
        let sub = tmp.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        if !git_available()
            || !Command::new("git")
                .arg("init")
                .arg("-q")
                .arg(&tmp)
                .status()
                .is_ok_and(|s| s.success())
        {
            let _ = std::fs::remove_dir_all(&tmp);
            return;
        }
        std::fs::write(sub.join("x.txt"), "x").unwrap();
        std::fs::write(tmp.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(sub.join("y.log"), "y").unwrap();
        assert_eq!(repo_root(&sub).as_deref(), Some(tmp.as_path()));
        assert_eq!(resolve_git_dir(&tmp.join(".git")), Some(tmp.join(".git")));
        let job = GitJob::start(&sub, None).unwrap();
        let t = Instant::now();
        while !job.take_ready() && t.elapsed() < TIMEOUT {
            std::thread::sleep(Duration::from_millis(10));
        }
        let v = job.view().cloned().unwrap();
        assert_eq!(v.all, Some(Mark::Untracked));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
