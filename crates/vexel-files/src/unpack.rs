//! Recursive extraction: extracts the chosen archives (or every archive below the
//! chosen folders), then the archives that came out of them, and so on. Multi-volume
//! sets (`x.part1.rar`, `x.rar` + `x.r00`, `x.7z.001`, `x.zip` + `x.z01`) are extracted
//! once, through their first volume. Optionally deletes each archive with all its
//! volumes, but only after it was extracted without error.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use crate::fileops::{JobResult, TaskCtx};

/// Nesting levels below the chosen archives (an archive bomb ends here).
const MAX_DEPTH: usize = 8;

/// Formats that get extracted when they are *found* (inside an extracted archive or
/// a chosen folder). Disk images and installer cabinets only when picked by hand.
fn is_container(name_lower: &str) -> bool {
    [
        ".zip", ".rar", ".7z", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2",
        ".tar.zst", ".tzst", ".tar.lz4",
    ]
    .iter()
    .any(|s| name_lower.ends_with(s))
}

/// Where the volume number sits in a file name: `(prefix, digits, suffix)` with
/// `prefix + digits + suffix == name`.
#[derive(Debug, PartialEq, Eq)]
enum Volume<'a> {
    /// `x.part3.rar`: every part has the same prefix / suffix, the head has number 1.
    Numbered {
        prefix: &'a str,
        digits: &'a str,
        suffix: &'a str,
    },
    /// `x.r00` / `x.z01` / `x.s00`: belongs to `x.rar` / `x.zip` (the head).
    Old { base: &'a str, head_ext: &'a str },
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn volume(name: &str) -> Option<Volume<'_>> {
    let lower = name.to_ascii_lowercase();
    // x.partN.rar
    if lower.ends_with(".rar") {
        let stem = &name[..name.len() - 4];
        if let Some(dot) = stem.rfind('.') {
            let part = &stem[dot + 1..];
            // `get`: byte 4 can sit inside a character ("x.Ägäis.rar").
            let is_part = part
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("part"))
                && part.get(4..).is_some_and(all_digits);
            if is_part {
                let start = dot + 5;
                return Some(Volume::Numbered {
                    prefix: &name[..start],
                    digits: &name[start..name.len() - 4],
                    suffix: &name[name.len() - 4..],
                });
            }
        }
        return None;
    }
    let dot = name.rfind('.')?;
    let ext = &name[dot + 1..];
    let base = &name[..dot];
    // x.7z.001, x.zip.001, x.rar.001, x.tar.001
    if ext.len() >= 3 && all_digits(ext) {
        let inner = base.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if base.contains('.') && ["7z", "zip", "rar", "tar"].contains(&inner.as_str()) {
            return Some(Volume::Numbered {
                prefix: &name[..dot + 1],
                digits: ext,
                suffix: "",
            });
        }
        return None;
    }
    // x.r00 (rar), x.s00 (old rar beyond r99), x.z01 (split zip)
    // `get`: the extension may start with a multi-byte character ("x.über").
    if ext.len() >= 3 && ext.get(1..).is_some_and(all_digits) {
        let head_ext = match ext.as_bytes()[0].to_ascii_lowercase() {
            b'r' | b's' => "rar",
            b'z' => "zip",
            _ => return None,
        };
        return Some(Volume::Old { base, head_ext });
    }
    None
}

/// An existing file in `dir` named like `want`, case-insensitively (`X.RAR`).
fn find_ci(dir: &Path, want: &str) -> Option<PathBuf> {
    let exact = dir.join(want);
    if exact.is_file() {
        return Some(exact);
    }
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(want))
                && p.is_file()
        })
}

/// The file to hand to the extractor for `path`: its first volume, or `path` itself.
/// `None` when it is a later volume whose first one is missing.
pub fn volume_head(path: &Path) -> Option<PathBuf> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Some(path.to_path_buf());
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    match volume(name) {
        None => Some(path.to_path_buf()),
        Some(Volume::Numbered {
            prefix,
            digits,
            suffix,
        }) => {
            if digits.parse::<u64>() == Ok(1) {
                return Some(path.to_path_buf());
            }
            // Same width first; a set that grew past its width (`part1` … `part10`)
            // has its head under a shorter number.
            (1..=digits.len())
                .rev()
                .find_map(|w| find_ci(dir, &format!("{prefix}{:0w$}{suffix}", 1)))
        }
        Some(Volume::Old { base, head_ext }) => find_ci(dir, &format!("{base}.{head_ext}")),
    }
}

/// Every volume of the set `head` starts (including `head`), sorted.
pub fn volume_members(head: &Path) -> Vec<PathBuf> {
    let mut out = vec![head.to_path_buf()];
    let (Some(name), Some(dir)) = (head.file_name().and_then(|n| n.to_str()), head.parent()) else {
        return out;
    };
    let lower = name.to_ascii_lowercase();
    // Old style: x.rar → x.r00…, x.s00…; x.zip → x.z01…
    let old_base = [".rar", ".zip"]
        .iter()
        .find(|e| lower.ends_with(*e))
        .map(|_| &name[..name.len() - 4]);
    let numbered = volume(name).and_then(|v| match v {
        Volume::Numbered {
            prefix,
            digits,
            suffix,
        } => Some((prefix, digits.len(), suffix)),
        Volume::Old { .. } => None,
    });
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    // (sequence index, path): the head is index 0 of a numbered set; old-style
    // volumes count r00 = 0 … r99 = 99, s00 = 100 …, z01 = 0 ….
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p == head || !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Some(n) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some((prefix, width, suffix)) = numbered {
            if n.len() > prefix.len() + suffix.len() && n.starts_with(prefix) && n.ends_with(suffix)
            {
                let digits = &n[prefix.len()..n.len() - suffix.len()];
                // Numbers are zero-padded to the head's width: `part02` is no volume
                // of `part1` (another set of the same name), `part10` is.
                let same_set =
                    digits.len() == width || (digits.len() > width && !digits.starts_with('0'));
                if all_digits(digits) && same_set {
                    if let Ok(i) = digits.parse::<u64>() {
                        // part1 is the head (index 0), part2 index 1, ...
                        found.push((i.saturating_sub(1), p.clone()));
                    }
                }
            }
        } else if let Some(base) = old_base {
            if let Some(Volume::Old { base: b, head_ext }) = volume(n) {
                if b == base && lower.ends_with(head_ext) {
                    let ext = &n[b.len() + 1..];
                    let num: u64 = ext[1..].parse().unwrap_or(u64::MAX);
                    let i = match ext.as_bytes()[0].to_ascii_lowercase() {
                        b's' => num.saturating_add(100),
                        b'z' => num.wrapping_sub(1),
                        _ => num,
                    };
                    found.push((i, p.clone()));
                }
            }
        }
    }
    // Only an unbroken run counts: a stray `data.z80` next to `data.zip` is not a
    // volume of it (and must never be deleted with it).
    found.sort();
    let first = u64::from(numbered.is_some());
    for (next, (i, p)) in (first..).zip(found) {
        if i != next {
            break;
        }
        out.push(p);
    }
    out.sort();
    out
}

/// Whether `path` names an archive or one volume of a multi-volume set.
pub fn is_volume_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| volume(n).is_some())
}

/// Name without the volume part, for the folder an archive extracts into:
/// `x.part1.rar` → `x.rar`, `x.7z.001` → `x.7z`.
pub fn strip_volume(name: &str) -> String {
    match volume(name) {
        Some(Volume::Numbered {
            prefix, suffix: "", ..
        }) => prefix.trim_end_matches('.').to_string(),
        Some(Volume::Numbered { prefix, suffix, .. }) => {
            // prefix ends in ".part"
            format!("{}{suffix}", &prefix[..prefix.len() - 5])
        }
        Some(Volume::Old { base, head_ext }) => format!("{base}.{head_ext}"),
        None => name.to_string(),
    }
}

/// Whether recursive extraction can start from `path` (a folder or an archive).
pub fn can_start(path: &Path) -> bool {
    let is_real_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    is_real_dir || crate::fs_ops::is_archive_path(path)
}

/// Archives below `dir` (symlinks are not followed), as first volumes.
fn find_archives(dir: &Path, ctx: &TaskCtx, out: &mut Vec<PathBuf>) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if ctx.cancelled() {
            return;
        }
        let Ok(rd) = fs::read_dir(&d) else {
            continue;
        };
        let mut files = Vec::new();
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name();
            let name = name.to_string_lossy();
            if t.is_dir() {
                if !name.starts_with(".vexel-extract-") {
                    stack.push(e.path());
                }
            } else if t.is_file() {
                files.push(e.path());
            }
        }
        files.sort();
        for f in files {
            let Some(head) = volume_head(&f) else {
                continue;
            };
            let lower = strip_volume(&head.file_name().unwrap_or_default().to_string_lossy())
                .to_ascii_lowercase();
            if is_container(&lower) {
                out.push(head);
            }
        }
    }
}

/// Outcome counters, for the status line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub extracted: usize,
    pub deleted: usize,
    pub failed: usize,
}

fn size_of(members: &[PathBuf]) -> u64 {
    members
        .iter()
        .filter_map(|m| fs::metadata(m).ok())
        .map(|m| m.len())
        .sum()
}

/// Queues `head` once (the same set can be reached through several of its volumes).
fn enqueue(
    seen: &mut HashSet<PathBuf>,
    queue: &mut VecDeque<(PathBuf, usize)>,
    ctx: &mut TaskCtx,
    head: PathBuf,
    depth: usize,
) {
    let key = fs::canonicalize(&head).unwrap_or_else(|_| head.clone());
    if seen.insert(key) {
        ctx.progress.total_bytes += size_of(&volume_members(&head));
        ctx.progress.total_items += 1;
        queue.push_back((head, depth));
    }
}

/// Runs the whole recursive extraction. `roots` are archives (any supported format)
/// or folders (searched for container archives). Without `nested` archives inside the
/// archives stay as they are.
pub fn run(
    roots: &[PathBuf],
    delete: bool,
    nested: bool,
    ctx: &mut TaskCtx,
) -> (JobResult, Summary) {
    let mut res = JobResult::default();
    let mut sum = Summary::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    for root in roots {
        if fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
            let mut found = Vec::new();
            find_archives(root, ctx, &mut found);
            for f in found {
                enqueue(&mut seen, &mut queue, ctx, f, 0);
            }
        } else {
            match volume_head(root) {
                Some(head) => enqueue(&mut seen, &mut queue, ctx, head, 0),
                None => {
                    sum.failed += 1;
                    res.errors.push(vexel_i18n::tf(
                        "files.unpack.first_volume_missing",
                        &[("name", &crate::app_dialogs::file_name(root))],
                    ));
                }
            }
        }
    }
    ctx.report(true);

    let mut dirs: Vec<PathBuf> = Vec::new();
    while let Some((head, depth)) = queue.pop_front() {
        if ctx.cancelled() {
            res.cancelled = true;
            break;
        }
        let name = crate::app_dialogs::file_name(&head);
        let members = volume_members(&head);
        let bytes = size_of(&members);
        let dest = head.parent().map(Path::to_path_buf).unwrap_or_default();
        ctx.progress.current = name.clone();
        ctx.report(true);

        let cancel = ctx.cancel_flag();
        let result = crate::fs_ops::extract_archive_with(&head, &dest, &|| {
            cancel.load(std::sync::atomic::Ordering::SeqCst)
        });
        match result {
            Ok(out) => {
                sum.extracted += 1;
                res.first.get_or_insert_with(|| out.clone());
                if !dirs.contains(&dest) {
                    dirs.push(dest.clone());
                }
                if delete {
                    for m in &members {
                        match fs::remove_file(m) {
                            Ok(()) => sum.deleted += 1,
                            Err(e) => res
                                .errors
                                .push(format!("{}: {e}", crate::app_dialogs::file_name(m))),
                        }
                    }
                }
                if nested && depth + 1 < MAX_DEPTH {
                    let mut found = Vec::new();
                    find_archives(&out, ctx, &mut found);
                    for f in found {
                        enqueue(&mut seen, &mut queue, ctx, f, depth + 1);
                    }
                }
            }
            Err(_) if ctx.cancelled() => {
                res.cancelled = true;
                break;
            }
            Err(e) => {
                sum.failed += 1;
                res.errors.push(format!("{name}: {e}"));
            }
        }
        ctx.progress.done_items += 1;
        ctx.progress.done_bytes = (ctx.progress.done_bytes + bytes).min(ctx.progress.total_bytes);
        ctx.report(true);
    }
    res.count = sum.extracted;
    res.dirs = dirs;
    (res, sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path) {
        fs::write(p, b"x").unwrap();
    }

    #[test]
    fn volume_names() {
        assert_eq!(strip_volume("Film.part01.rar"), "Film.rar");
        assert_eq!(strip_volume("a.b.7z.001"), "a.b.7z");
        assert_eq!(strip_volume("x.r07"), "x.rar");
        assert_eq!(strip_volume("x.z01"), "x.zip");
        assert_eq!(strip_volume("plain.rar"), "plain.rar");
        assert!(volume("notes.001").is_none());
        assert!(volume("photo.raw").is_none());
        assert!(volume("report.partial.rar").is_none());
        assert!(volume("a.part.rar").is_none());
        // Never slice inside a character (these panicked).
        assert!(volume("Urlaub.Ägäis.rar").is_none());
        assert!(volume("Brief.über").is_none());
        assert!(volume("文件.文档").is_none());
        assert!(!is_volume_path(Path::new("Dr.Öhler Rechnung")));
        assert_eq!(strip_volume("Ägäis.part2.rar"), "Ägäis.rar");
    }

    #[test]
    fn heads_and_members() {
        let tmp = std::env::temp_dir().join(format!("vexel-unpack-vol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        for n in [
            "f.part01.rar",
            "f.part02.rar",
            "f.part03.rar",
            "f.part05.rar",
            "g.rar",
            "g.r00",
            "g.r01",
            "g.r05",
            "z.zip",
            "z.z01",
            "z.z80",
            "h.7z.001",
            "h.7z.002",
            "lone.part2.rar",
            "other.rar",
        ] {
            touch(&tmp.join(n));
        }
        assert_eq!(
            volume_head(&tmp.join("f.part05.rar")),
            Some(tmp.join("f.part01.rar"))
        );
        assert_eq!(volume_head(&tmp.join("g.r01")), Some(tmp.join("g.rar")));
        assert_eq!(
            volume_head(&tmp.join("h.7z.002")),
            Some(tmp.join("h.7z.001"))
        );
        assert_eq!(volume_head(&tmp.join("lone.part2.rar")), None);
        assert_eq!(
            volume_head(&tmp.join("other.rar")),
            Some(tmp.join("other.rar"))
        );

        let names = |head: &str| -> Vec<String> {
            volume_members(&tmp.join(head))
                .iter()
                .map(|p| crate::app_dialogs::file_name(p))
                .collect()
        };
        assert_eq!(
            names("f.part01.rar"),
            ["f.part01.rar", "f.part02.rar", "f.part03.rar"]
        );
        assert_eq!(names("g.rar"), ["g.r00", "g.r01", "g.rar"]);
        assert_eq!(names("h.7z.001"), ["h.7z.001", "h.7z.002"]);
        assert_eq!(names("other.rar"), ["other.rar"]);
        assert_eq!(names("z.zip"), ["z.z01", "z.zip"]);

        // A set that outgrew its number width, next to a stranger with padding.
        for n in 1..=11 {
            touch(&tmp.join(format!("w.part{n}.rar")));
        }
        touch(&tmp.join("w.part02.rar"));
        touch(&tmp.join("w.part003.rar"));
        assert_eq!(
            volume_head(&tmp.join("w.part11.rar")),
            Some(tmp.join("w.part1.rar"))
        );
        let w = names("w.part1.rar");
        assert_eq!(w.len(), 11, "{w:?}");
        assert!(!w.contains(&"w.part02.rar".to_string()), "{w:?}");
        assert!(!w.contains(&"w.part003.rar".to_string()), "{w:?}");
        assert!(w.contains(&"w.part10.rar".to_string()), "{w:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    fn have(bin: &str) -> bool {
        std::process::Command::new(bin)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok()
    }

    fn tar_gz(dir: &Path, out: &str, items: &[&str]) {
        let st = std::process::Command::new("tar")
            .arg("-czf")
            .arg(dir.join(out))
            .arg("-C")
            .arg(dir)
            .args(items)
            .status()
            .unwrap();
        assert!(st.success());
    }

    #[test]
    fn nested_extract_and_delete() {
        if !have("tar") {
            return;
        }
        let tmp = std::env::temp_dir().join(format!("vexel-unpack-rec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        // inner.tar.gz holds deep.txt; outer.tar.gz holds inner.tar.gz + top.txt
        fs::write(tmp.join("deep.txt"), b"deep").unwrap();
        tar_gz(&tmp, "inner.tar.gz", &["deep.txt"]);
        fs::remove_file(tmp.join("deep.txt")).unwrap();
        fs::write(tmp.join("top.txt"), b"top").unwrap();
        tar_gz(&tmp, "outer.tar.gz", &["inner.tar.gz", "top.txt"]);
        fs::remove_file(tmp.join("inner.tar.gz")).unwrap();
        fs::remove_file(tmp.join("top.txt")).unwrap();
        // A broken archive must stay.
        fs::write(tmp.join("broken.tar.gz"), b"not an archive").unwrap();

        let (tx, _rx) = std::sync::mpsc::channel();
        let mut ctx = crate::fileops::test_task_ctx(tx);
        let (res, sum) = run(
            &[tmp.join("outer.tar.gz"), tmp.join("broken.tar.gz")],
            true,
            true,
            &mut ctx,
        );
        assert_eq!(
            sum,
            Summary {
                extracted: 2,
                deleted: 2,
                failed: 1
            },
            "{:?}",
            res.errors
        );
        assert!(tmp.join("outer/top.txt").is_file());
        assert!(tmp.join("outer/inner/deep.txt").is_file());
        assert!(!tmp.join("outer.tar.gz").exists());
        assert!(!tmp.join("outer/inner.tar.gz").exists());
        assert!(tmp.join("broken.tar.gz").exists());

        // Without delete, from a folder: archives stay, nothing is extracted twice.
        let dir = tmp.join("folder");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/a.txt"), b"a").unwrap();
        tar_gz(&dir.join("sub"), "a.tar.gz", &["a.txt"]);
        fs::remove_file(dir.join("sub/a.txt")).unwrap();
        let (res, sum) = run(std::slice::from_ref(&dir), false, true, &mut ctx);
        assert_eq!(sum.extracted, 1, "{:?}", res.errors);
        assert!(dir.join("sub/a.tar.gz").is_file());
        assert!(dir.join("sub/a/a.txt").is_file());

        // "Extract here": several archives, each next to itself, inner ones stay.
        fs::write(tmp.join("inner.tar.gz"), b"inner").unwrap();
        tar_gz(&tmp, "x.tar.gz", &["inner.tar.gz"]);
        let (res, sum) = run(
            &[dir.join("sub/a.tar.gz"), tmp.join("x.tar.gz")],
            false,
            false,
            &mut ctx,
        );
        assert_eq!((sum.extracted, sum.failed), (2, 0), "{:?}", res.errors);
        assert_eq!(res.first, Some(dir.join("sub/a (1)")));
        assert!(dir.join("sub/a (1)/a.txt").is_file());
        assert!(tmp.join("x/inner.tar.gz").is_file());
        let _ = fs::remove_dir_all(&tmp);
    }
}
