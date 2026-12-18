//! Older versions of files from Btrfs snapshots of `/home` in snapper's layout:
//! `/home/.snapshots/<N>/snapshot/` mirrors `/home` read-only, `<N>/info.xml`
//! holds the date (UTC), type and description.
//!
//! Everything here is plain filesystem access, no snapper call: a system without
//! a readable `/home/.snapshots` simply has no versions ([`available`]), and the
//! UI hides its entries. Path mapping is lexical and rejects `..`; anything that
//! would leave `/home` (or a snapshot) through a symlink is refused when listing
//! and restoring.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// Folder below the snapshotted root that holds the snapshots.
pub const SNAP_DIR: &str = ".snapshots";

/// Root whose snapshots Files offers (`/home`; `VEXEL_FILES_SNAPSHOT_HOME`
/// points it at a fake tree for testing outside a snapper system).
pub fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        std::env::var_os("VEXEL_FILES_SNAPSHOT_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from("/home"))
    })
}

/// `home/.snapshots` exists and this user may list it (one `access()` call).
pub fn available(home: &Path) -> bool {
    let Ok(c) = CString::new(home.join(SNAP_DIR).as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c.as_ptr(), libc::R_OK | libc::X_OK) == 0 }
}

/// One snapshot of `home`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub num: u64,
    /// Unix seconds; the folder's mtime when `info.xml` has no date.
    pub date: i64,
    pub description: String,
    /// snapper type (`single`, `pre`, `post`) or cleanup (`timeline`, `number`).
    pub kind: String,
    /// `home/.snapshots/<num>/snapshot`
    pub root: PathBuf,
}

/// Where a path inside a snapshot belongs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapLoc {
    pub num: u64,
    /// Path below `home` (empty for `home` itself).
    pub rel: PathBuf,
}

/// Lexical check: absolute, no `..` (`.` components are dropped by `components`).
fn clean_abs(p: &Path) -> Option<PathBuf> {
    if !p.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::RootDir | Component::Normal(_) => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// `live` relative to `home`, if it is a live path there (not the snapshots).
pub fn live_rel(home: &Path, live: &Path) -> Option<PathBuf> {
    let live = clean_abs(live)?;
    let rel = live.strip_prefix(home).ok()?;
    if rel
        .components()
        .next()
        .is_some_and(|c| c.as_os_str() == SNAP_DIR)
    {
        return None;
    }
    Some(rel.to_path_buf())
}

/// `home/.snapshots/<num>/snapshot/<rel>`
pub fn snapshot_path(home: &Path, num: u64, rel: &Path) -> PathBuf {
    let base = home.join(SNAP_DIR).join(num.to_string()).join("snapshot");
    if rel.as_os_str().is_empty() {
        base
    } else {
        base.join(rel)
    }
}

/// Snapshot number and live-relative path of `p` if it lies in a snapshot of `home`.
pub fn parse_snapshot_path(home: &Path, p: &Path) -> Option<SnapLoc> {
    let p = clean_abs(p)?;
    let rest = p.strip_prefix(home.join(SNAP_DIR)).ok()?;
    let mut comps = rest.components();
    let num = comps.next()?.as_os_str().to_str()?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = num.parse::<u64>().ok().filter(|n| *n > 0)?;
    if comps.next()?.as_os_str() != "snapshot" {
        return None;
    }
    Some(SnapLoc {
        num,
        rel: comps.as_path().to_path_buf(),
    })
}

/// The live path a snapshot path belongs to.
pub fn live_path(home: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        home.to_path_buf()
    } else {
        home.join(rel)
    }
}

/// `rel` below `base` without passing through a symlink (the last component may
/// be one: it is the entry itself and gets copied as a link). `None` when a
/// component is missing or a folder on the way is a symlink.
pub fn resolve_inside(base: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = base.to_path_buf();
    let mut comps = rel.components().peekable();
    while let Some(c) = comps.next() {
        let Component::Normal(name) = c else {
            return None;
        };
        cur.push(name);
        let meta = fs::symlink_metadata(&cur).ok()?;
        if comps.peek().is_some() && !meta.is_dir() {
            return None;
        }
    }
    fs::symlink_metadata(&cur).ok()?;
    Some(cur)
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_tag(raw: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = raw.find(&open)? + open.len();
    let end = raw[start..].find(&format!("</{tag}>"))? + start;
    Some(xml_unescape(raw[start..end].trim()))
}

/// `YYYY-MM-DD HH:MM:SS` in UTC (snapper's `info.xml`) to Unix seconds.
pub fn parse_snapper_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    if s.len() < 16 || s.as_bytes()[4] != b'-' || s.as_bytes()[7] != b'-' {
        return None;
    }
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm) = (num(11..13)?, num(14..16)?);
    let ss = if s.len() >= 19 { num(17..19)? } else { 0 };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// `(num, date, description, kind)` from an `info.xml`.
pub fn parse_info_xml(raw: &str) -> Option<(u64, Option<i64>, String, String)> {
    let num = xml_tag(raw, "num")?.parse::<u64>().ok()?;
    let date = xml_tag(raw, "date").and_then(|d| parse_snapper_date(&d));
    let description = xml_tag(raw, "description").unwrap_or_default();
    let kind = xml_tag(raw, "cleanup")
        .filter(|c| !c.is_empty())
        .or_else(|| xml_tag(raw, "type"))
        .unwrap_or_default();
    Some((num, date, description, kind))
}

fn mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Reads snapshot `num` of `home`; `None` if its tree is missing.
pub fn read_snapshot(home: &Path, num: u64) -> Option<Snapshot> {
    let root = snapshot_path(home, num, Path::new(""));
    let dir = root.parent()?.to_path_buf();
    let meta = fs::metadata(&root).ok().filter(|m| m.is_dir())?;
    let info = fs::read_to_string(dir.join("info.xml"))
        .ok()
        .and_then(|raw| parse_info_xml(&raw))
        .filter(|(n, ..)| *n == num);
    let (date, description, kind) = match info {
        Some((_, date, desc, kind)) => (date.unwrap_or_else(|| mtime_secs(&meta)), desc, kind),
        None => (mtime_secs(&meta), String::new(), String::new()),
    };
    Some(Snapshot {
        num,
        date,
        description,
        kind,
        root,
    })
}

/// All snapshots of `home`, newest first.
pub fn list_snapshots(home: &Path) -> Vec<Snapshot> {
    let Ok(rd) = fs::read_dir(home.join(SNAP_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<Snapshot> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            if !name.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            read_snapshot(home, name.parse().ok()?)
        })
        .collect();
    out.sort_by(|a, b| b.date.cmp(&a.date).then(b.num.cmp(&a.num)));
    out
}

type InfoCache = HashMap<(PathBuf, u64), Option<Snapshot>>;

/// Snapshot info for the banner, read once per number.
pub fn snapshot_cached(home: &Path, num: u64) -> Option<Snapshot> {
    static CACHE: Mutex<Option<InfoCache>> = Mutex::new(None);
    let mut guard = CACHE.lock().ok()?;
    let map = guard.get_or_insert_with(HashMap::new);
    map.entry((home.to_path_buf(), num))
        .or_insert_with(|| read_snapshot(home, num))
        .clone()
}

/// What an entry looks like (now or in a snapshot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryState {
    pub is_dir: bool,
    /// Bytes for files and links, 0 for folders.
    pub size: u64,
    pub mtime: i64,
}

impl EntryState {
    pub fn of(path: &Path) -> Option<Self> {
        let m = fs::symlink_metadata(path).ok()?;
        Some(Self {
            is_dir: m.is_dir(),
            size: if m.is_dir() { 0 } else { m.len() },
            mtime: mtime_secs(&m),
        })
    }
}

/// One version of an entry: the newest of a run of identical snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub snap: Snapshot,
    /// The entry inside the snapshot.
    pub path: PathBuf,
    pub state: EntryState,
    /// Size or modification time differ from the current entry (or it is gone).
    pub differs: bool,
    /// Older snapshots right after this one with the same size and time.
    pub same_older: usize,
}

#[derive(Debug, Clone)]
pub struct VersionList {
    pub current: Option<EntryState>,
    pub versions: Vec<Version>,
}

/// Size and time decide (folders: time only, their size is not measured).
pub fn differs(a: &EntryState, b: Option<&EntryState>) -> bool {
    match b {
        None => true,
        Some(b) => a.is_dir != b.is_dir || a.mtime != b.mtime || (!a.is_dir && a.size != b.size),
    }
}

/// Folds runs of identical consecutive versions (newest first) into their newest.
pub fn collapse(versions: Vec<Version>) -> Vec<Version> {
    let mut out: Vec<Version> = Vec::with_capacity(versions.len());
    for v in versions {
        if let Some(last) = out.last_mut() {
            if !differs(&last.state, Some(&v.state)) {
                last.same_older += 1;
                continue;
            }
        }
        out.push(v);
    }
    out
}

/// Every snapshot of `home` that has `live`, newest first, identical runs folded.
/// Refuses paths outside `home` (also through symlinked folders).
pub fn list_versions(home: &Path, live: &Path) -> Result<VersionList, String> {
    let outside = || vexel_i18n::t("files.snap.outside");
    let lexical = clean_abs(live).ok_or_else(outside)?;
    // The folder on the way is resolved (a symlink into /etc must not count as
    // /home); the entry itself stays as it is (a link is a version of itself).
    let real = match (lexical.parent(), lexical.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent)
            .map_err(|e| e.to_string())?
            .join(name),
        _ => return Err(outside()),
    };
    let real_home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let rel = live_rel(&real_home, &real)
        .filter(|r| !r.as_os_str().is_empty())
        .ok_or_else(outside)?;
    let current = EntryState::of(&lexical);
    let versions = list_snapshots(home)
        .into_iter()
        .filter_map(|snap| {
            let path = resolve_inside(&snap.root, &rel)?;
            let state = EntryState::of(&path)?;
            Some(Version {
                differs: differs(&state, current.as_ref()),
                snap,
                path,
                state,
                same_older: 0,
            })
        })
        .collect();
    Ok(VersionList {
        current,
        versions: collapse(versions),
    })
}

/// Checks that restoring into `dir` stays inside `home` and creates it if needed
/// (a deleted folder comes back with its file).
pub fn prepare_restore_dir(home: &Path, dir: &Path) -> Result<(), String> {
    let outside = || vexel_i18n::t("files.snap.outside");
    let dir = clean_abs(dir).ok_or_else(outside)?;
    live_rel(home, &dir).ok_or_else(outside)?;
    // The nearest existing ancestor decides where the new folders really go.
    let mut existing = dir.as_path();
    while fs::symlink_metadata(existing).is_err() {
        existing = existing.parent().ok_or_else(outside)?;
    }
    let real = fs::canonicalize(existing).map_err(|e| e.to_string())?;
    let real_home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    live_rel(&real_home, &real).ok_or_else(outside)?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())
}

/// `name (Snapshot 12.12. 14:00).ext`, the name of a restored copy (folders
/// keep their whole name in front).
pub fn copy_name(name: &str, is_dir: bool, date: i64) -> String {
    let t = date as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    let two = |n: i32| format!("{n:02}");
    let when = vexel_i18n::tf(
        "files.snap.copy_date",
        &[
            ("m", &two(tm.tm_mon + 1)),
            ("d", &two(tm.tm_mday)),
            ("H", &two(tm.tm_hour)),
            ("M", &two(tm.tm_min)),
        ],
    );
    let (stem, ext) = if is_dir {
        (name.to_string(), String::new())
    } else {
        crate::fs_ops::split_for_suffix(name)
    };
    vexel_i18n::tf(
        "files.snap.copy_name",
        &[("name", &stem), ("date", &when), ("ext", &ext)],
    )
    // Never a path: a separator in a translation must not move the copy.
    .replace('/', "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vexel-snap-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn info(num: u64, date: &str, desc: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?>\n<snapshot>\n  <type>single</type>\n  <num>{num}</num>\n  \
             <date>{date}</date>\n  <description>{desc}</description>\n  \
             <cleanup>timeline</cleanup>\n</snapshot>\n"
        )
    }

    fn make_snap(home: &Path, num: u64, date: &str) -> PathBuf {
        let dir = home.join(SNAP_DIR).join(num.to_string());
        fs::create_dir_all(dir.join("snapshot")).unwrap();
        fs::write(dir.join("info.xml"), info(num, date, "timeline")).unwrap();
        dir.join("snapshot")
    }

    fn write_at(path: &Path, data: &str, mtime: i64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(mtime as u64))
            .unwrap();
    }

    #[test]
    fn maps_live_and_snapshot_paths() {
        let home = Path::new("/home");
        assert_eq!(
            live_rel(home, Path::new("/home/ml/a.txt")),
            Some(PathBuf::from("ml/a.txt"))
        );
        assert_eq!(live_rel(home, Path::new("/home")), Some(PathBuf::new()));
        assert_eq!(
            live_rel(home, Path::new("/home/./ml/a")),
            Some(PathBuf::from("ml/a"))
        );
        assert_eq!(live_rel(home, Path::new("/etc/passwd")), None);
        assert_eq!(live_rel(home, Path::new("/homeX/ml")), None);
        assert_eq!(live_rel(home, Path::new("/home/ml/../../etc")), None);
        assert_eq!(live_rel(home, Path::new("ml/a")), None);
        assert_eq!(
            live_rel(home, Path::new("/home/.snapshots/3/snapshot")),
            None
        );

        let snap = snapshot_path(home, 12, Path::new("ml/a.txt"));
        assert_eq!(snap, PathBuf::from("/home/.snapshots/12/snapshot/ml/a.txt"));
        assert_eq!(
            parse_snapshot_path(home, &snap),
            Some(SnapLoc {
                num: 12,
                rel: PathBuf::from("ml/a.txt")
            })
        );
        assert_eq!(
            parse_snapshot_path(home, Path::new("/home/.snapshots/7/snapshot")),
            Some(SnapLoc {
                num: 7,
                rel: PathBuf::new()
            })
        );
        assert_eq!(
            live_path(home, &PathBuf::from("ml/a.txt")),
            PathBuf::from("/home/ml/a.txt")
        );
        assert_eq!(live_path(home, Path::new("")), PathBuf::from("/home"));
        for bad in [
            "/home/.snapshots",
            "/home/.snapshots/7",
            "/home/.snapshots/7/info.xml",
            "/home/.snapshots/x7/snapshot",
            "/home/.snapshots/0/snapshot",
            "/home/.snapshots/7/snapshot/../../../etc",
            "/home/ml/.snapshots/7/snapshot",
            "/home/ml/a",
        ] {
            assert_eq!(parse_snapshot_path(home, Path::new(bad)), None, "{bad}");
        }
    }

    #[test]
    fn parses_info_xml_and_dates() {
        assert_eq!(parse_snapper_date("1970-01-01 00:00:00"), Some(0));
        assert_eq!(
            parse_snapper_date("2026-12-12 14:00:01"),
            Some(1_797_084_001)
        );
        assert_eq!(parse_snapper_date("2000-02-29 12:00:00"), Some(951_825_600));
        assert_eq!(parse_snapper_date("2026-13-01 00:00:00"), None);
        assert_eq!(parse_snapper_date("gestern"), None);
        let raw = info(12, "2026-12-12 14:00:01", "vor &lt;Update&gt; &amp; so");
        let (num, date, desc, kind) = parse_info_xml(&raw).unwrap();
        assert_eq!(num, 12);
        assert_eq!(date, Some(1_797_084_001));
        assert_eq!(desc, "vor <Update> & so");
        assert_eq!(kind, "timeline");
        assert!(parse_info_xml("<snapshot></snapshot>").is_none());
    }

    fn v(num: u64, size: u64, mtime: i64) -> Version {
        Version {
            snap: Snapshot {
                num,
                date: num as i64,
                description: String::new(),
                kind: String::new(),
                root: PathBuf::new(),
            },
            path: PathBuf::new(),
            state: EntryState {
                is_dir: false,
                size,
                mtime,
            },
            differs: true,
            same_older: 0,
        }
    }

    #[test]
    fn collapses_identical_runs() {
        let out = collapse(vec![
            v(9, 5, 100),
            v(8, 5, 100),
            v(7, 5, 100),
            v(6, 4, 90),
            v(5, 5, 100),
        ]);
        let nums: Vec<(u64, usize)> = out.iter().map(|v| (v.snap.num, v.same_older)).collect();
        assert_eq!(nums, vec![(9, 2), (6, 0), (5, 0)]);
        let cur = EntryState {
            is_dir: false,
            size: 5,
            mtime: 100,
        };
        assert!(!differs(&v(1, 5, 100).state, Some(&cur)));
        assert!(differs(&v(1, 6, 100).state, Some(&cur)));
        assert!(differs(&v(1, 5, 101).state, Some(&cur)));
        assert!(differs(&cur, None));
        let dir = |size, mtime| EntryState {
            is_dir: true,
            size,
            mtime,
        };
        assert!(!differs(&dir(0, 3), Some(&dir(4096, 3))));
    }

    #[test]
    fn lists_versions_from_a_fake_tree() {
        let home = tmpdir("list");
        let s1 = make_snap(&home, 1, "2026-12-10 08:00:00");
        let s2 = make_snap(&home, 2, "2026-12-11 08:00:00");
        let s3 = make_snap(&home, 3, "2026-12-12 08:00:00");
        make_snap(&home, 4, "2026-12-13 08:00:00");
        write_at(&s1.join("ml/doc.txt"), "old", 1000);
        write_at(&s2.join("ml/doc.txt"), "newer", 2000);
        write_at(&s3.join("ml/doc.txt"), "newer", 2000);
        write_at(&home.join("ml/doc.txt"), "current!", 3000);
        fs::create_dir_all(home.join(SNAP_DIR).join("junk")).unwrap();

        let list = list_versions(&home, &home.join("ml/doc.txt")).unwrap();
        let got: Vec<(u64, usize, bool)> = list
            .versions
            .iter()
            .map(|v| (v.snap.num, v.same_older, v.differs))
            .collect();
        // Snapshot 4 lacks the file; 3 and 2 are the same version.
        assert_eq!(got, vec![(3, 1, true), (1, 0, true)]);
        assert_eq!(list.versions[0].path, s3.join("ml/doc.txt"));
        assert_eq!(list.versions[0].state.size, 5);
        assert_eq!(list.current.unwrap().size, 8);

        // A file that is gone now: every version differs.
        fs::remove_file(home.join("ml/doc.txt")).unwrap();
        let list = list_versions(&home, &home.join("ml/doc.txt")).unwrap();
        assert!(list.current.is_none());
        assert_eq!(list.versions.len(), 2);

        assert!(list_versions(&home, Path::new("/etc/passwd")).is_err());
        assert!(list_versions(&home, &home.join(".snapshots/1/snapshot/ml")).is_err());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn symlinks_do_not_leave_home_or_the_snapshot() {
        let home = tmpdir("links");
        let outside = tmpdir("links-out");
        write_at(&outside.join("secret"), "x", 10);
        let s1 = make_snap(&home, 1, "2026-12-10 08:00:00");
        // In the snapshot, ml/docs was a link out of it.
        fs::create_dir_all(s1.join("ml")).unwrap();
        std::os::unix::fs::symlink(&outside, s1.join("ml/docs")).unwrap();
        fs::create_dir_all(home.join("ml/docs")).unwrap();
        write_at(&home.join("ml/docs/secret"), "y", 20);
        let list = list_versions(&home, &home.join("ml/docs/secret")).unwrap();
        assert!(list.versions.is_empty());
        // The link itself is a version of ml/docs.
        assert!(resolve_inside(&s1, Path::new("ml/docs")).is_some());
        assert!(resolve_inside(&s1, Path::new("ml/docs/secret")).is_none());
        assert!(resolve_inside(&s1, Path::new("ml/../ml")).is_none());

        // A live folder that is a link out of home is not under home.
        std::os::unix::fs::symlink(&outside, home.join("ml/out")).unwrap();
        assert!(list_versions(&home, &home.join("ml/out/secret")).is_err());
        assert!(prepare_restore_dir(&home, &home.join("ml/out")).is_err());
        assert!(prepare_restore_dir(&home, &home.join("ml/out/new")).is_err());
        assert!(prepare_restore_dir(&home, &home.join(".snapshots/1/snapshot")).is_err());
        assert!(prepare_restore_dir(&home, &outside).is_err());
        // A missing folder in home is created.
        prepare_restore_dir(&home, &home.join("ml/gone/deeper")).unwrap();
        assert!(home.join("ml/gone/deeper").is_dir());
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn lists_snapshots_newest_first() {
        let home = tmpdir("order");
        assert!(list_snapshots(&home).is_empty());
        assert!(!available(&home));
        make_snap(&home, 2, "2026-12-11 08:00:00");
        make_snap(&home, 10, "2026-12-12 08:00:00");
        make_snap(&home, 3, "2026-12-01 08:00:00");
        // Without info.xml the folder time counts.
        fs::create_dir_all(home.join(SNAP_DIR).join("11/snapshot")).unwrap();
        assert!(available(&home));
        let nums: Vec<u64> = list_snapshots(&home).iter().map(|s| s.num).collect();
        assert_eq!(nums, vec![11, 10, 2, 3]);
        assert_eq!(snapshot_cached(&home, 10).unwrap().description, "timeline");
        assert!(snapshot_cached(&home, 99).is_none());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn copy_names_keep_the_extension() {
        let n = copy_name("Bericht.odt", false, 1_797_084_001);
        assert!(n.starts_with("Bericht (Snapshot "), "{n}");
        assert!(n.ends_with(").odt"), "{n}");
        let n = copy_name("backup.tar.gz", false, 0);
        assert!(n.ends_with(").tar.gz"), "{n}");
        let n = copy_name("Fotos.2024", true, 0);
        assert!(
            n.starts_with("Fotos.2024 (Snapshot ") && n.ends_with(')'),
            "{n}"
        );
        assert!(!copy_name("a", false, 0).contains('/'));
    }
}
