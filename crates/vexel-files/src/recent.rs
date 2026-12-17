//! "Recently used" from the shared `recently-used.xbel` (GTK apps write the same
//! file), shown as a virtual folder. Files opened from VEXEL Files are recorded.

use std::fs;
use std::path::{Path, PathBuf};

use crate::fs_ops::{classify_entry, format_timestamp, FileEntry};

const MAX_SHOWN: usize = 200;
const MAX_KEPT: usize = 1000;

/// The virtual folder's path. The NUL byte makes every real file system call on
/// it (or on anything joined to it) fail instead of touching a real directory.
pub fn recent_dir() -> PathBuf {
    PathBuf::from("/\0recent")
}

pub fn is_recent(p: &Path) -> bool {
    p.as_os_str() == "/\0recent"
}

pub fn xbel_path() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::fs_ops::home_dir().join(".local/share"))
        .join("recently-used.xbel")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: PathBuf,
    /// Last use (newest of modified / visited), epoch seconds.
    pub used: i64,
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let start = tag.find(&key)? + key.len();
    let len = tag[start..].find('"')?;
    Some(&tag[start..start + len])
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// `2026-12-16T20:01:02.123456Z` → epoch seconds (UTC).
pub fn parse_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec)
}

pub fn format_iso(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000000Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// All `file://` bookmarks of an xbel document, newest first.
pub fn parse(xml: &str) -> Vec<Item> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<bookmark ") {
        rest = &rest[i..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..end];
        rest = &rest[end..];
        let Some(href) = attr(tag, "href").map(xml_unescape) else {
            continue;
        };
        let Some(path) = crate::dnd::decode_uri(&href) else {
            continue;
        };
        let used = ["modified", "visited", "added"]
            .iter()
            .filter_map(|k| attr(tag, k).and_then(parse_iso))
            .max()
            .unwrap_or(0);
        out.push(Item { path, used });
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.used));
    out
}

pub fn load() -> Vec<Item> {
    fs::read_to_string(xbel_path())
        .map(|s| parse(&s))
        .unwrap_or_default()
}

/// The listing for the virtual folder: existing files, newest first. The date
/// column shows the last use, the note where the file lives.
pub fn entries(show_hidden: bool) -> Vec<FileEntry> {
    let mut out = Vec::new();
    for item in load() {
        if out.len() >= MAX_SHOWN {
            break;
        }
        let Ok(meta) = fs::metadata(&item.path) else {
            continue;
        };
        let name = item
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_hidden = name.starts_with('.');
        if is_hidden && !show_hidden {
            continue;
        }
        let is_dir = meta.is_dir();
        let is_exec = {
            use std::os::unix::fs::PermissionsExt;
            !is_dir && meta.permissions().mode() & 0o111 != 0
        };
        let (kind, ext_badge) = classify_entry(&name, is_dir, is_exec);
        let note = item.path.parent().map(crate::trash::tilde);
        out.push(FileEntry {
            name,
            is_dir,
            is_hidden,
            is_symlink: false,
            size: if is_dir { 0 } else { meta.len() },
            modified_secs: item.used,
            modified_str: format_timestamp(item.used),
            kind,
            ext_badge,
            note,
            path: item.path,
        });
    }
    out
}

fn bookmark_block(uri: &str, mime: &str, now: &str) -> String {
    format!(
        "  <bookmark href=\"{uri}\" added=\"{now}\" modified=\"{now}\" visited=\"{now}\">\n    \
<info>\n      <metadata owner=\"http://freedesktop.org\">\n        \
<mime:mime-type type=\"{mime}\"/>\n        <bookmark:applications>\n          \
<bookmark:application name=\"VEXEL Files\" exec=\"&apos;vexel-files %u&apos;\" modified=\"{now}\" count=\"1\"/>\n        \
</bookmark:applications>\n      </metadata>\n    </info>\n  </bookmark>\n",
        uri = xml_escape(uri),
        mime = xml_escape(mime),
    )
}

const EMPTY_DOC: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xbel version=\"1.0\"\n      \
xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n      \
xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\"\n>\n</xbel>\n";

/// Byte range of the `<bookmark …>…</bookmark>` element for `uri`.
fn find_block(xml: &str, uri: &str) -> Option<(usize, usize)> {
    let needle = format!("<bookmark href=\"{}\"", xml_escape(uri));
    let start = xml.find(&needle)?;
    let close = xml[start..].find("</bookmark>")? + start + "</bookmark>".len();
    // Swallow the line break after the element.
    let end = if xml[close..].starts_with('\n') {
        close + 1
    } else {
        close
    };
    // And the indentation before it.
    let line_start = xml[..start].rfind('\n').map(|i| i + 1).unwrap_or(start);
    let begin = if xml[line_start..start].trim().is_empty() {
        line_start
    } else {
        start
    };
    Some((begin, end))
}

/// Returns `xml` with `uri` recorded as used now (moved to the end, as GTK does).
pub fn with_added(xml: &str, uri: &str, mime: &str, now: i64) -> String {
    let mut doc = if xml.contains("</xbel>") {
        xml.to_string()
    } else {
        EMPTY_DOC.to_string()
    };
    if let Some((a, b)) = find_block(&doc, uri) {
        doc.replace_range(a..b, "");
    }
    // Keep the file bounded: drop the oldest entries.
    let items = parse(&doc);
    if items.len() >= MAX_KEPT {
        for old in &items[MAX_KEPT - 1..] {
            if let Some((a, b)) = find_block(&doc, &crate::mime::file_uri(&old.path)) {
                doc.replace_range(a..b, "");
            }
        }
    }
    let at = doc.rfind("</xbel>").unwrap_or(doc.len());
    doc.insert_str(at, &bookmark_block(uri, mime, &format_iso(now)));
    doc
}

pub fn with_removed(xml: &str, uri: &str) -> String {
    let mut doc = xml.to_string();
    while let Some((a, b)) = find_block(&doc, uri) {
        doc.replace_range(a..b, "");
    }
    doc
}

fn write_atomic(text: &str) -> std::io::Result<()> {
    let path = xbel_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("xbel.vexel-{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Records that `path` was opened (errors are ignored: this is a convenience).
pub fn add(path: &Path) {
    if path.is_dir() {
        return;
    }
    let mime = crate::mime::MimeDb::global().type_for_path(path);
    let uri = crate::mime::file_uri(path);
    // Only a missing file counts as empty: on any other read error (not UTF-8, I/O,
    // permissions) writing would replace every other app's history.
    let xml = match fs::read_to_string(xbel_path()) {
        Ok(xml) => xml,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!("recently-used.xbel not readable, not recording: {e}");
            return;
        }
    };
    let _ = write_atomic(&with_added(&xml, &uri, &mime, now_secs()));
}

pub fn remove(paths: &[PathBuf]) -> std::io::Result<()> {
    let mut xml = fs::read_to_string(xbel_path())?;
    for p in paths {
        xml = with_removed(&xml, &crate::mime::file_uri(p));
    }
    write_atomic(&xml)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_roundtrip() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2026-12-16T20:01:02.123456Z"), Some(1797451262));
        assert_eq!(format_iso(1797451262), "2026-12-16T20:01:02.000000Z");
        assert_eq!(parse_iso(&format_iso(951782400)), Some(951782400)); // 2000-02-29
    }

    #[test]
    fn add_parse_remove() {
        let xml = with_added("", "file:///home/u/a%20b.txt", "text/plain", 1000);
        let xml = with_added(&xml, "file:///home/u/c.png", "image/png", 3000);
        let xml = with_added(&xml, "file:///home/u/a%20b.txt", "text/plain", 5000);
        let items = parse(&xml);
        assert_eq!(
            items
                .iter()
                .map(|i| (i.path.clone(), i.used))
                .collect::<Vec<_>>(),
            vec![
                (PathBuf::from("/home/u/a b.txt"), 5000),
                (PathBuf::from("/home/u/c.png"), 3000)
            ]
        );
        assert_eq!(xml.matches("<bookmark ").count(), 2);
        let xml = with_removed(&xml, "file:///home/u/c.png");
        assert_eq!(parse(&xml).len(), 1);
        assert!(xml.trim_end().ends_with("</xbel>"));
    }

    #[test]
    fn parses_gtk_file() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0" xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks" xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info">
<bookmark href="file:///tmp/x&amp;y.txt" added="2026-01-01T10:00:00.1Z" modified="2026-01-02T10:00:00.1Z" visited="2026-01-01T11:00:00.1Z"><info/></bookmark>
<bookmark href="https://example.org/" added="2026-01-03T10:00:00Z"/>
</xbel>"#;
        let items = parse(xml);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, PathBuf::from("/tmp/x&y.txt"));
        assert_eq!(items[0].used, parse_iso("2026-01-02T10:00:00Z").unwrap());
    }
}
