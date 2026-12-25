//! Pure part of the FileChooser backend: portal options → `vexel-files --choose` argv, and
//! the picker's stdout → portal results. No D-Bus and no processes in here, so all of it is
//! unit-tested.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// One filter rule `(us)`: kind 0 = glob pattern, 1 = MIME type.
pub type FilterRule = (u32, String);
/// `(sa(us))`: label plus rules.
pub type Filter = (String, Vec<FilterRule>);
/// `(ssa(ss)s)`: id, label, options `(id, label)`, default. No options = boolean checkbox.
pub type Choice = (String, String, Vec<(String, String)>, String);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Open,
    Save,
}

/// Everything the picker gets told, already decoded from the portal options.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChooserArgs {
    pub mode: Mode,
    pub multiple: bool,
    pub directory: bool,
    pub title: String,
    pub accept_label: Option<String>,
    pub current_name: Option<String>,
    pub current_folder: Option<PathBuf>,
    pub current_file: Option<PathBuf>,
    pub filters: Vec<Filter>,
    pub current_filter: Option<usize>,
    pub choices: Vec<Choice>,
    pub parent_window: String,
}

impl ChooserArgs {
    /// Command line for `vexel-files` (without the program name).
    pub fn to_argv(&self) -> Vec<OsString> {
        let mut argv: Vec<OsString> = vec!["--choose".into()];
        argv.push(
            match self.mode {
                Mode::Open => "open",
                Mode::Save => "save",
            }
            .into(),
        );
        if self.multiple {
            argv.push("--multiple".into());
        }
        if self.directory {
            argv.push("--directory".into());
        }
        // `--flag=value` in one argument: a value starting with `-` (a file name
        // like "-notes.txt", a title like "--- Export ---") would otherwise be
        // parsed as an unknown flag and the dialog would not open.
        let mut push = |flag: &str, value: OsString| {
            let mut arg = OsString::from(format!("{flag}="));
            arg.push(value);
            argv.push(arg);
        };
        if !self.title.is_empty() {
            push("--title", self.title.clone().into());
        }
        if let Some(label) = self.accept_label.as_ref().filter(|l| !l.is_empty()) {
            push("--accept-label", label.into());
        }
        if let Some(name) = self.current_name.as_ref().filter(|n| !n.is_empty()) {
            push("--current-name", name.into());
        }
        if let Some(dir) = &self.current_folder {
            push("--current-folder", dir.clone().into());
        }
        if let Some(file) = &self.current_file {
            push("--current-file", file.clone().into());
        }
        for filter in &self.filters {
            push("--filter", encode_filter(filter).into());
        }
        if let Some(index) = self.current_filter.filter(|i| *i < self.filters.len()) {
            push("--current-filter", index.to_string().into());
        }
        for choice in &self.choices {
            push("--choice", encode_choice(choice).into());
        }
        if !self.parent_window.is_empty() {
            push("--parent-window", self.parent_window.clone().into());
        }
        argv
    }
}

/// Percent-escapes the separators of the picker's filter/choice syntax (and of its
/// `choice ID VALUE` output lines), so apps' labels and ids can contain them.
pub fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '|' | ';' | '=' | ' ' | '\n' | '\r' => {
                out.push_str(&format!("%{:02X}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

/// Inverse of [`escape_field`] (as the picker writes its output).
pub fn unescape_field(s: &str) -> String {
    let raw = s.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16);
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(h), Some(l)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                out.push((h << 4 | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `LABEL|glob:*.png;mime:image/png` — unknown rule kinds are dropped; label and
/// patterns are [`escape_field`]ed.
fn encode_filter((label, rules): &Filter) -> String {
    let rules: Vec<String> = rules
        .iter()
        .filter_map(|(kind, pattern)| match kind {
            0 => Some(format!("glob:{}", escape_field(pattern))),
            1 => Some(format!("mime:{}", escape_field(pattern))),
            _ => None,
        })
        .collect();
    format!("{}|{}", escape_field(label), rules.join(";"))
}

/// `ID|LABEL|DEFAULT|optid=optlabel;optid2=optlabel2` (empty option list = checkbox),
/// every field [`escape_field`]ed.
fn encode_choice((id, label, options, default): &Choice) -> String {
    let options: Vec<String> = options
        .iter()
        .map(|(oid, olabel)| format!("{}={}", escape_field(oid), escape_field(olabel)))
        .collect();
    format!(
        "{}|{}|{}|{}",
        escape_field(id),
        escape_field(label),
        escape_field(default),
        options.join(";")
    )
}

/// Index of `current` in `filters`; a filter that is not in the list gets appended (the
/// portal allows `current_filter` without `filters`).
pub fn resolve_current_filter(filters: &mut Vec<Filter>, current: Option<Filter>) -> Option<usize> {
    let current = current?;
    if let Some(index) = filters.iter().position(|f| *f == current) {
        return Some(index);
    }
    filters.push(current);
    Some(filters.len() - 1)
}

/// Portal byte-array paths (`ay`) are NUL-terminated; everything from the first NUL on is
/// dropped. Empty → `None`.
pub fn decode_path_bytes(bytes: &[u8]) -> Option<PathBuf> {
    let bytes = bytes.split(|b| *b == 0).next().unwrap_or_default();
    (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
}

/// What the picker printed on stdout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChooserOutput {
    pub uris: Vec<String>,
    pub filter: Option<usize>,
    pub choices: Vec<(String, String)>,
}

pub fn parse_output(stdout: &str) -> ChooserOutput {
    let mut out = ChooserOutput::default();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("file://") {
            out.uris.push(line.to_string());
        } else if let Some(index) = line.strip_prefix("filter ") {
            out.filter = index.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("choice ") {
            let (id, value) = rest.split_once(' ').unwrap_or((rest, ""));
            if !id.is_empty() {
                out.choices
                    .push((unescape_field(id), unescape_field(value)));
            }
        }
    }
    out
}

/// One `(id, value)` per requested choice: the picker's answer, else the app's default.
pub fn merge_choices(requested: &[Choice], answered: &[(String, String)]) -> Vec<(String, String)> {
    requested
        .iter()
        .map(|(id, _, _, default)| {
            let value = answered
                .iter()
                .rev()
                .find(|(aid, _)| aid == id)
                .map_or(default, |(_, v)| v);
            (id.clone(), value.clone())
        })
        .collect()
}

/// `file://` URI for an absolute path, percent-encoding everything but unreserved bytes and `/`.
pub fn path_to_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// Inverse of [`path_to_uri`]; `None` for anything that is not a local `file://` URI.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let raw = rest.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                bytes.push((h << 4 | l) as u8);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

/// SaveFiles: the (NUL-terminated) proposed names, reduced to their last path component so
/// an app can't smuggle `../` past the folder the user picked. One name per entry: apps
/// map the returned URIs by position, so an unusable name (empty, `..`) becomes "file"
/// instead of being dropped.
pub fn decode_file_names(files: &[Vec<u8>]) -> Vec<OsString> {
    files
        .iter()
        .map(|f| {
            decode_path_bytes(f)
                .and_then(|p| p.file_name().map(OsStr::to_os_string))
                .unwrap_or_else(|| OsString::from("file"))
        })
        .collect()
}

/// Fit a collision suffix into the destination filesystem's byte limit. Keep the
/// extension when possible and never split a UTF-8 character in a valid name.
fn numbered_name(name: &OsStr, n: usize, max: usize) -> std::io::Result<OsString> {
    if n == 1 && name.len() <= max {
        return Ok(name.to_owned());
    }
    let suffix = if n == 1 {
        String::new()
    } else {
        format!(" ({n})")
    };
    let room = max
        .checked_sub(suffix.len())
        .filter(|&n| n >= 4)
        .ok_or(std::io::ErrorKind::InvalidInput)?;
    let path = Path::new(name);
    let ext = path.extension().filter(|ext| ext.len() + 5 <= room);
    let stem = if ext.is_some() {
        path.file_stem().unwrap_or(name)
    } else {
        name
    };
    let limit = room - ext.map_or(0, |e| e.len() + 1);
    let end = stem
        .to_str()
        .map_or_else(|| limit.min(stem.len()), |s| s.floor_char_boundary(limit));
    let mut candidate = stem.as_bytes()[..end].to_vec();
    candidate.extend_from_slice(suffix.as_bytes());
    if let Some(ext) = ext {
        candidate.push(b'.');
        candidate.extend_from_slice(ext.as_bytes());
    }
    Ok(OsString::from_vec(candidate))
}

/// Keep the caller's order. Remember the next suffix per basename so batches of
/// identical names don't rescan the directory and every earlier proposal.
pub fn save_files_uris(
    folder: &Path,
    names: &[OsString],
    max: usize,
    exists: impl Fn(&Path) -> std::io::Result<bool>,
) -> std::io::Result<Vec<String>> {
    use std::collections::{HashMap, HashSet};
    let mut used = HashSet::with_capacity(names.len());
    let mut next = HashMap::new();
    let mut uris = Vec::with_capacity(names.len());
    for name in names {
        let base = numbered_name(name, 1, max)?;
        let n = next.entry(base.clone()).or_insert(1);
        loop {
            let candidate = numbered_name(&base, *n, max)?;
            *n += 1;
            let path = folder.join(&candidate);
            if used.insert(candidate) && !exists(&path)? {
                uris.push(path_to_uri(&path));
                break;
            }
        }
    }
    Ok(uris)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn minimal_open_argv() {
        let args = ChooserArgs::default();
        assert_eq!(args.to_argv(), os(&["--choose", "open"]));
    }

    #[test]
    fn full_open_argv() {
        let args = ChooserArgs {
            mode: Mode::Open,
            multiple: true,
            directory: false,
            title: "Bilder öffnen".into(),
            accept_label: Some("Öffnen".into()),
            current_folder: Some("/home/ml/Bilder".into()),
            filters: vec![
                (
                    "Bilder".into(),
                    vec![
                        (0, "*.png".into()),
                        (0, "*.jpg".into()),
                        (1, "image/png".into()),
                    ],
                ),
                ("Alle".into(), vec![(0, "*".into()), (7, "ignored".into())]),
            ],
            current_filter: Some(1),
            choices: vec![
                (
                    "enc".into(),
                    "Kodierung".into(),
                    vec![
                        ("utf8".into(), "UTF-8".into()),
                        ("latin1".into(), "Latin-1".into()),
                    ],
                    "utf8".into(),
                ),
                (
                    "ro".into(),
                    "Schreibgeschützt".into(),
                    vec![],
                    "false".into(),
                ),
            ],
            parent_window: "wayland:abc".into(),
            ..Default::default()
        };
        assert_eq!(
            args.to_argv(),
            os(&[
                "--choose",
                "open",
                "--multiple",
                "--title=Bilder öffnen",
                "--accept-label=Öffnen",
                "--current-folder=/home/ml/Bilder",
                "--filter=Bilder|glob:*.png;glob:*.jpg;mime:image/png",
                "--filter=Alle|glob:*",
                "--current-filter=1",
                "--choice=enc|Kodierung|utf8|utf8=UTF-8;latin1=Latin-1",
                "--choice=ro|Schreibgeschützt|false|",
                "--parent-window=wayland:abc",
            ])
        );
    }

    #[test]
    fn save_argv_and_empty_values_skipped() {
        let args = ChooserArgs {
            mode: Mode::Save,
            accept_label: Some(String::new()),
            current_name: Some("Brief.odt".into()),
            current_file: Some("/tmp/Brief.odt".into()),
            current_filter: Some(3), // out of range: dropped
            ..Default::default()
        };
        assert_eq!(
            args.to_argv(),
            os(&[
                "--choose",
                "save",
                "--current-name=Brief.odt",
                "--current-file=/tmp/Brief.odt",
            ])
        );
    }

    #[test]
    fn directory_flag() {
        let args = ChooserArgs {
            directory: true,
            ..Default::default()
        };
        assert_eq!(args.to_argv(), os(&["--choose", "open", "--directory"]));
    }

    #[test]
    fn non_utf8_folder_passes_through() {
        let dir = PathBuf::from(OsString::from_vec(b"/tmp/\xffx".to_vec()));
        let args = ChooserArgs {
            current_folder: Some(dir.clone()),
            ..Default::default()
        };
        let mut want = OsString::from("--current-folder=");
        want.push(dir);
        assert_eq!(args.to_argv()[2], want);
    }

    #[test]
    fn dash_values_and_separators_survive() {
        let args = ChooserArgs {
            mode: Mode::Save,
            current_name: Some("-notes.txt".into()),
            choices: vec![(
                "id x".into(),
                "Lab|el".into(),
                vec![("o=1".into(), "L;1".into())],
                "o=1".into(),
            )],
            ..Default::default()
        };
        assert_eq!(
            args.to_argv(),
            os(&[
                "--choose",
                "save",
                "--current-name=-notes.txt",
                "--choice=id%20x|Lab%7Cel|o%3D1|o%3D1=L%3B1",
            ])
        );
        let out = parse_output("choice id%20x o%3D1\n");
        assert_eq!(out.choices, vec![("id x".into(), "o=1".into())]);
    }

    #[test]
    fn current_filter_found_or_appended() {
        let png: Filter = ("PNG".into(), vec![(0, "*.png".into())]);
        let txt: Filter = ("Text".into(), vec![(1, "text/plain".into())]);
        let mut filters = vec![png.clone(), txt.clone()];
        assert_eq!(
            resolve_current_filter(&mut filters, Some(txt.clone())),
            Some(1)
        );
        assert_eq!(filters.len(), 2);
        assert_eq!(resolve_current_filter(&mut filters, None), None);

        let other: Filter = ("PNG".into(), vec![(0, "*.PNG".into())]);
        assert_eq!(
            resolve_current_filter(&mut filters, Some(other.clone())),
            Some(2)
        );
        assert_eq!(filters[2], other);

        let mut empty = Vec::new();
        assert_eq!(
            resolve_current_filter(&mut empty, Some(png.clone())),
            Some(0)
        );
        assert_eq!(empty, vec![png]);
    }

    #[test]
    fn nul_terminated_bytes() {
        assert_eq!(decode_path_bytes(b"/home/ml\0"), Some("/home/ml".into()));
        assert_eq!(decode_path_bytes(b"/home/ml"), Some("/home/ml".into()));
        assert_eq!(decode_path_bytes(b"/a\0garbage\0"), Some("/a".into()));
        assert_eq!(decode_path_bytes(b"\0"), None);
        assert_eq!(decode_path_bytes(b""), None);
        assert_eq!(
            decode_path_bytes(b"/tmp/\xff\0"),
            Some(PathBuf::from(OsString::from_vec(b"/tmp/\xff".to_vec())))
        );
    }

    #[test]
    fn file_names_are_reduced_to_basename() {
        let files = vec![
            b"a.txt\0".to_vec(),
            b"../../etc/passwd\0".to_vec(),
            b"\0".to_vec(),
            b"..\0".to_vec(),
        ];
        // One name per entry: apps map the URIs by position.
        assert_eq!(
            decode_file_names(&files),
            os(&["a.txt", "passwd", "file", "file"])
        );
    }

    #[test]
    fn parse_full_output() {
        let out = parse_output(
            "file:///home/ml/a%20b.png\nfile:///home/ml/c.png\r\nfilter 1\nchoice enc latin1\nchoice title Mein Titel\nchoice empty\nnoise\n",
        );
        assert_eq!(
            out.uris,
            vec!["file:///home/ml/a%20b.png", "file:///home/ml/c.png"]
        );
        assert_eq!(out.filter, Some(1));
        assert_eq!(
            out.choices,
            vec![
                ("enc".into(), "latin1".into()),
                ("title".into(), "Mein Titel".into()),
                ("empty".into(), String::new()),
            ]
        );
    }

    #[test]
    fn parse_empty_and_bad_filter() {
        assert_eq!(parse_output(""), ChooserOutput::default());
        assert_eq!(parse_output("filter x\n").filter, None);
    }

    #[test]
    fn choices_fall_back_to_defaults() {
        let requested: Vec<Choice> = vec![
            (
                "enc".into(),
                "E".into(),
                vec![("a".into(), "A".into())],
                "a".into(),
            ),
            ("ro".into(), "R".into(), vec![], "false".into()),
        ];
        let answered = vec![("ro".into(), "true".into()), ("unknown".into(), "x".into())];
        assert_eq!(
            merge_choices(&requested, &answered),
            vec![("enc".into(), "a".into()), ("ro".into(), "true".into())]
        );
    }

    #[test]
    fn uri_roundtrip() {
        let path = PathBuf::from(OsString::from_vec(
            b"/home/ml/Mein Ordner/\xc3\xa4#%?.txt".to_vec(),
        ));
        let uri = path_to_uri(&path);
        assert_eq!(uri, "file:///home/ml/Mein%20Ordner/%C3%A4%23%25%3F.txt");
        assert_eq!(uri_to_path(&uri), Some(path));
        assert_eq!(uri_to_path("file://localhost/tmp/x"), Some("/tmp/x".into()));
        assert_eq!(uri_to_path("file:///tmp/50%"), Some("/tmp/50%".into()));
        assert_eq!(uri_to_path("https://example.org/"), None);
        assert_eq!(uri_to_path("file://host/x"), None);
    }

    #[test]
    fn unique_names() {
        let names = os(&["b.txt", "a.txt", "Ordner"]);
        let taken = |p: &Path| {
            Ok(matches!(
                p.file_name().unwrap().to_str(),
                Some("a.txt" | "a (2).txt" | "Ordner")
            ))
        };
        let paths = save_files_uris(Path::new("/"), &names, 255, taken).unwrap();
        assert_eq!(
            paths
                .iter()
                .map(|uri| uri_to_path(uri).unwrap().into_os_string())
                .collect::<Vec<_>>(),
            os(&["/b.txt", "/a (3).txt", "/Ordner (2)"])
        );
    }

    #[test]
    fn large_batches_check_each_candidate_once_and_keep_suffixes_readable() {
        let names = vec![OsString::from("ä".repeat(130) + ".txt"); 4_000];
        let checks = std::cell::Cell::new(0);
        let uris = save_files_uris(Path::new("/"), &names, 255, |_| {
            checks.set(checks.get() + 1);
            Ok(checks.get() == 1)
        })
        .unwrap();
        assert_eq!(checks.get(), 4001);
        let first = uri_to_path(&uris[0]).unwrap();
        assert!(first.file_name().unwrap().len() <= 255);
        assert!(first.to_str().unwrap().ends_with(" (2).txt"));
        let last = uri_to_path(&uris[3999]).unwrap();
        assert!(last.file_name().unwrap().len() <= 255);
        assert!(last.to_str().unwrap().ends_with(" (4001).txt"));
    }

    #[test]
    fn non_utf8_names_keep_their_bytes_and_failed_probes_are_not_free_paths() {
        let raw = OsStr::from_bytes(b"abc\xffdefghijkl.png");
        let name = numbered_name(raw, 2, 14).unwrap();
        assert_eq!(name.as_bytes(), b"abc\xffde (2).png");
        let result = save_files_uris(Path::new("/"), &[name], 255, |_| {
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn save_files_join_folder() {
        let folder = Path::new("/home/ml/Export");
        let names = os(&["a.txt", "b c.txt", "a.txt"]);
        let exists = |p: &Path| p == Path::new("/home/ml/Export/b c.txt");
        assert_eq!(
            save_files_uris(folder, &names, 255, |p| Ok(exists(p))).unwrap(),
            vec![
                "file:///home/ml/Export/a.txt",
                "file:///home/ml/Export/b%20c%20%282%29.txt",
                "file:///home/ml/Export/a%20%282%29.txt",
            ]
        );
    }
}
